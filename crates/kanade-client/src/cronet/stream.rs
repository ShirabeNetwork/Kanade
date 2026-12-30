//! One bidirectional stream as `AsyncRead` and `AsyncWrite`.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::future::poll_fn;
use std::io;
use std::mem::MaybeUninit;
use std::ops::Range;
use std::pin::Pin;
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker, ready};

use kanade_proto::datagram::Payloads;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;

use super::{Count, Engine, ffi, net_error};
use crate::meter::{Hold, LARGE, Meter, SMALL};
use crate::transport::{self, Head, Headers};

/// Received datagrams that nobody has picked up yet, in bytes. Reading them
/// takes microseconds, so this is for moments when the system is busy.
const MAX_WAITING: usize = 1 << 20;
/// Batches of datagrams that Cronet's thread has not taken over yet.
const MAX_SENDING: usize = 64;

/// `REQUEST_PRIORITY_MEDIUM`, what a page's own requests use.
const PRIORITY: c_int = 3;

static CALLBACKS: ffi::Callbacks = ffi::Callbacks {
    on_stream_ready,
    on_response_headers_received,
    on_read_completed,
    on_write_completed,
    on_response_trailers_received,
    on_succeeded,
    on_failed,
    on_canceled,
};

static DATAGRAM_CALLBACKS: ffi::DatagramCallbacks = ffi::DatagramCallbacks {
    on_datagrams_ready,
    on_datagram_received,
    on_datagrams_sent,
};

/// Cancelled when dropped.
#[derive(Debug)]
pub struct Stream {
    shared: Arc<Shared>,
}

/// Owned by the [`Stream`] and, until its last callback, by Cronet's stream.
#[derive(Debug)]
struct Shared {
    api: ffi::Api,
    datagrams: Option<ffi::Datagrams>,
    /// Counts Cronet's stream.
    count: Arc<Count>,
    meter: Arc<Meter>,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    /// Null before the start and after the last callback.
    stream: *mut ffi::Stream,
    head: Option<oneshot::Sender<io::Result<Head>>>,
    read: Read,
    write: Write,
    /// The network error that ended the stream.
    failure: Option<c_int>,
    read_buffer: Buffer,
    /// Only while Cronet has it.
    write_buffer: Option<Buffer>,
    reader: Option<Waker>,
    writer: Option<Waker>,
    datagrams: DatagramState,
}

#[derive(Debug)]
struct DatagramState {
    /// The largest payload; 0 until the connection is there.
    max: usize,
    received: Payloads,
    /// Batches that Cronet still reads from, oldest first. Nobody else
    /// touches them.
    sending: VecDeque<Vec<u8>>,
    /// For the bytes in both.
    hold: Hold,
    reader: Option<Waker>,
}

impl DatagramState {
    fn new(meter: &Arc<Meter>) -> Self {
        Self {
            max: 0,
            received: Payloads::default(),
            sending: VecDeque::new(),
            hold: Hold::new(0, meter),
            reader: None,
        }
    }

    fn count(&mut self) {
        let sending: usize = self.sending.iter().map(Vec::len).sum();
        self.hold.set(self.received.data.len() + sending);
    }

    fn submitted(&mut self, data: Vec<u8>, accepted: c_int) {
        // Kanade-Cronet forwards a C++ bool through the C int return value.
        if accepted != 0 {
            self.sending.push_back(data);
            self.count();
        }
    }

    fn complete(&mut self, data: *const c_char) {
        // Never release a different allocation, even on an unexpected callback.
        if let Some(i) = self.sending.iter().position(|v| v.as_ptr().cast() == data) {
            self.sending.remove(i);
            self.count();
        } else {
            tracing::debug!("unexpected Cronet datagram completion");
        }
    }
}

fn batch_sizes(total: usize, sizes: Vec<usize>) -> Option<Vec<c_int>> {
    let mut remaining = total;
    let lengths = sizes
        .into_iter()
        .map(|size| {
            remaining = remaining.checked_sub(size)?;
            c_int::try_from(size).ok()
        })
        .collect::<Option<Vec<_>>>()?;
    (remaining == 0).then_some(lengths)
}

// SAFETY: Cronet's functions may be called on any thread; the buffers follow
// the rules that `Buffer` states, whatever the thread.
unsafe impl Send for State {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Read {
    /// Cronet owns the read buffer.
    Pending,
    /// This part of it has not been taken yet.
    Ready(Range<usize>),
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Write {
    Idle,
    /// Cronet owns the write buffer.
    Pending,
    /// The end of the stream is on its way.
    Ending,
    Ended,
}

/// Memory that this code and Cronet's thread use in turns. No reference to
/// it exists while Cronet has it, and it lives until the last callback.
#[derive(Debug)]
struct Buffer {
    memory: NonNull<[MaybeUninit<u8>]>,
    _hold: Hold,
}

impl Buffer {
    fn new(len: usize, meter: &Arc<Meter>) -> Self {
        let memory = Box::new_uninit_slice(len);
        Self {
            memory: NonNull::from(Box::leak(memory)),
            _hold: Hold::new(len, meter),
        }
    }

    fn with(data: &[u8], meter: &Arc<Meter>) -> Self {
        let buffer = Self::new(data.len(), meter);
        // SAFETY: the new memory is as long as the data, and is not a part
        // of it.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), buffer.as_ptr().cast(), data.len()) };
        buffer
    }

    fn len(&self) -> usize {
        self.memory.len()
    }

    fn as_ptr(&self) -> *mut c_char {
        self.memory.as_ptr().cast()
    }

    /// # Safety
    /// Cronet must not have the buffer, and must have filled this part of it.
    unsafe fn get(&self, part: Range<usize>) -> &[u8] {
        assert!(part.start <= part.end && part.end <= self.len());
        // SAFETY: it is a part of the memory, which is initialized there, and
        // nobody writes to it now.
        unsafe {
            std::slice::from_raw_parts(self.as_ptr().cast::<u8>().add(part.start), part.len())
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: it came from a box in `new`. Whoever drops it has seen
        // Cronet's callback for it, or the last one.
        drop(unsafe { Box::from_raw(self.memory.as_ptr()) });
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ask for more data; the answer is a callback. Call this once per
    /// response head and per completed read. `len` is for a new buffer, if
    /// the old one has another length.
    fn start_read(&self, state: &mut State, len: usize) {
        state.read = Read::Pending;
        if !state.stream.is_null() {
            if state.read_buffer.len() != len {
                state.read_buffer = Buffer::new(len, &self.meter);
            }
            // SAFETY: the stream is alive, and the buffer is not touched
            // while the read is pending.
            unsafe {
                (self.api.stream_read)(state.stream, state.read_buffer.as_ptr(), len as c_int)
            };
        }
    }

    /// Send this, or without any the end of the stream.
    fn start_write(&self, state: &mut State, data: Option<&[u8]>) {
        let (write, data) = match data {
            Some(data) => (Write::Pending, data),
            None => (Write::Ending, &[][..]),
        };
        let buffer = Buffer::with(data, &self.meter);
        let (len, end) = (data.len() as c_int, write == Write::Ending);
        // SAFETY: the caller checked that the stream is alive; the buffer is
        // not touched and stays until the callback for this write. It is not
        // null, which Cronet would refuse, even without any data.
        unsafe { (self.api.stream_write)(state.stream, buffer.as_ptr(), len, end) };
        state.write = write;
        state.write_buffer = Some(buffer);
    }
}

impl State {
    fn broken(&self) -> io::Error {
        match self.failure {
            Some(code) => net_error(code),
            None => io::ErrorKind::BrokenPipe.into(),
        }
    }
}

fn wake(waker: &mut Option<Waker>) {
    if let Some(waker) = waker.take() {
        waker.wake();
    }
}

impl Stream {
    /// `kind`: the header that tells Cronet which sort of CONNECT this is.
    pub(super) async fn connect(
        engine: &Engine,
        path: &str,
        kind: (&'static str, &str),
        headers: Headers,
    ) -> io::Result<(Head, Self)> {
        let (sender, head) = oneshot::channel();
        // Dropping this, also when nobody awaits it any longer, cancels.
        let stream = Self::start(engine, path, kind, headers, sender)?;
        let head = head
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))??;
        Ok((head, stream))
    }

    fn start(
        engine: &Engine,
        path: &str,
        (kind, value): (&'static str, &str),
        headers: Headers,
        head: oneshot::Sender<io::Result<Head>>,
    ) -> io::Result<Self> {
        let engine = &*engine.0;
        let url = CString::new(format!("{}{path}", engine.url))?;
        // Extensions of the forks: what to connect to, and no protocol but
        // HTTP/3 whatever happened before.
        let control = [(kind, value.to_owned()), ("-force-quic", "true".to_owned())];
        let strings = control
            .into_iter()
            .chain(headers)
            .map(|(k, v)| Ok((CString::new(k)?, CString::new(v)?)))
            .collect::<Result<Vec<_>, std::ffi::NulError>>()?;
        let array: Vec<_> = strings
            .iter()
            .map(|(k, v)| ffi::Header {
                key: k.as_ptr(),
                value: v.as_ptr(),
            })
            .collect();
        let array = ffi::HeaderArray {
            count: array.len(),
            capacity: array.len(),
            headers: array.as_ptr(),
        };

        if !engine.count.enter() {
            let why = "the client has been stopped";
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, why));
        }
        let api = engine.api;
        let shared = Arc::new(Shared {
            api,
            datagrams: engine.datagrams,
            count: Arc::clone(&engine.count),
            meter: Arc::clone(&engine.meter),
            state: Mutex::new(State {
                stream: ptr::null_mut(),
                head: Some(head),
                read: Read::Pending,
                write: Write::Idle,
                failure: None,
                read_buffer: Buffer::new(SMALL, &engine.meter),
                write_buffer: None,
                reader: None,
                writer: None,
                datagrams: DatagramState::new(&engine.meter),
            }),
        });
        // Callbacks wait for the lock until the stream is stored.
        let mut state = shared.lock();
        let annotation = Arc::into_raw(Arc::clone(&shared));
        // SAFETY: the engine lives until this stream has left the count, and
        // the callbacks for ever. The annotation is a reference count that
        // the last callback gives back.
        let stream = unsafe {
            (api.stream_create)(
                engine.streams,
                annotation.cast::<c_void>().cast_mut(),
                &CALLBACKS,
            )
        };
        if let Some(datagrams) = engine.datagrams {
            // SAFETY: the stream has not started. The callbacks live for ever.
            unsafe { (datagrams.set_callbacks)(stream, &DATAGRAM_CALLBACKS) };
        }
        // SAFETY: the stream was just created; Cronet copies the strings.
        let result = unsafe {
            (api.stream_start)(
                stream,
                url.as_ptr(),
                PRIORITY,
                c"CONNECT".as_ptr(),
                &array,
                false,
            )
        };
        if result != 0 {
            // SAFETY: a stream that did not start makes no callbacks, so
            // both it and its reference count end here.
            unsafe {
                (api.stream_destroy)(stream);
                drop(Arc::from_raw(annotation));
            }
            engine.count.leave();
            return Err(io::Error::other(format!(
                "Cronet rejects the request ({result})"
            )));
        }
        state.stream = stream;
        drop(state);
        Ok(Self { shared })
    }
}

impl Stream {
    /// The datagrams of this request.
    pub(super) fn datagrams(&self) -> Datagrams {
        Datagrams {
            shared: Arc::clone(&self.shared),
        }
    }
}

/// They end with the [`Stream`].
#[derive(Debug)]
pub struct Datagrams {
    shared: Arc<Shared>,
}

impl transport::Datagrams for Datagrams {
    fn max_size(&self) -> usize {
        self.shared.lock().datagrams.max
    }

    fn send(&self, payloads: Payloads) {
        let Payloads { data, sizes } = payloads;
        let Ok(count) = c_int::try_from(sizes.len()) else {
            return;
        };
        let Some(sizes) = batch_sizes(data.len(), sizes) else {
            return;
        };
        let mut state = self.shared.lock();
        let room = state.datagrams.sending.len() < MAX_SENDING;
        let Some(api) = self.shared.datagrams.filter(|_| room && !sizes.is_empty()) else {
            return;
        };
        if state.stream.is_null() {
            return;
        }
        let stream = state.stream;
        // SAFETY: the stream is alive. Moving the vector into the queue does
        // not move its contents, which stay there untouched until Cronet is
        // done with them. It copies the sizes.
        let accepted = unsafe { (api.send)(stream, data.as_ptr().cast(), sizes.as_ptr(), count) };
        state.datagrams.submitted(data, accepted);
    }

    async fn receive(&self) -> Option<Payloads> {
        poll_fn(|cx| {
            let mut state = self.shared.lock();
            if !state.datagrams.received.is_empty() {
                let received = std::mem::take(&mut state.datagrams.received);
                state.datagrams.count();
                return Poll::Ready(Some(received));
            }
            if state.stream.is_null() {
                return Poll::Ready(None);
            }
            state.datagrams.reader = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let state = self.shared.lock();
        if !state.stream.is_null() {
            // SAFETY: the stream is alive. The last callback, now or soon,
            // frees it.
            unsafe { (self.shared.api.stream_cancel)(state.stream) };
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let shared = &self.shared;
        let mut state = shared.lock();
        match state.read.clone() {
            Read::End => Poll::Ready(Ok(())),
            Read::Pending if state.failure.is_some() => Poll::Ready(Err(state.broken())),
            // Finished without a failure: there is no more.
            Read::Pending if state.stream.is_null() => Poll::Ready(Ok(())),
            Read::Pending => {
                state.reader = Some(cx.waker().clone());
                Poll::Pending
            }
            Read::Ready(mut part) => {
                let len = part.len().min(out.remaining());
                // SAFETY: the read is complete, so Cronet has filled this part
                // and is done with the buffer.
                out.put_slice(unsafe { state.read_buffer.get(part.start..part.start + len) });
                part.start += len;
                if part.is_empty() {
                    // A full buffer means that there is more. Otherwise this
                    // one may wait for long, with memory that others need.
                    let have = state.read_buffer.len();
                    let more = part.end == have;
                    let next = if more { shared.meter.size(have) } else { SMALL };
                    shared.start_read(&mut state, next);
                } else {
                    state.read = Read::Ready(part);
                }
                Poll::Ready(Ok(()))
            }
        }
    }
}

impl Stream {
    /// Wait until no write is pending.
    fn poll_written(&self, cx: &Context<'_>) -> Poll<MutexGuard<'_, State>> {
        let mut state = self.shared.lock();
        let pending = matches!(state.write, Write::Pending | Write::Ending);
        if pending && !state.stream.is_null() {
            state.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(state)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = ready!(self.poll_written(cx));
        if state.stream.is_null() || state.write != Write::Idle {
            return Poll::Ready(Err(state.broken()));
        }
        let len = data.len().min(self.shared.meter.size(0));
        if len > 0 {
            self.shared.start_write(&mut state, Some(&data[..len]));
        }
        Poll::Ready(Ok(len))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let state = ready!(self.poll_written(cx));
        Poll::Ready(match state.failure {
            Some(code) => Err(net_error(code)),
            None => Ok(()),
        })
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            let mut state = ready!(self.poll_written(cx));
            if state.write == Write::Ended {
                return Poll::Ready(Ok(()));
            }
            if state.stream.is_null() {
                return Poll::Ready(Err(state.broken()));
            }
            // Goes round to wait for it.
            self.shared.start_write(&mut state, None);
        }
    }
}

/// # Safety
/// `stream` comes from a callback that is not after the last one.
unsafe fn shared<'a>(stream: *mut ffi::Stream) -> &'a Shared {
    // SAFETY: the annotation is the reference count from `Stream::start`,
    // which the last callback has not given back yet.
    unsafe { &*(*stream).annotation.cast::<Shared>() }
}

extern "C" fn on_stream_ready(_: *mut ffi::Stream) {}

extern "C" fn on_response_trailers_received(_: *mut ffi::Stream, _: *const ffi::HeaderArray) {}

unsafe extern "C" fn on_response_headers_received(
    stream: *mut ffi::Stream,
    headers: *const ffi::HeaderArray,
    protocol: *const c_char,
) {
    // SAFETY: called by Cronet before the last callback, with arrays and
    // strings that are valid during the call.
    let (shared, headers, protocol) = unsafe {
        let array = &*headers;
        let headers: Vec<_> = (0..array.count)
            .map(|i| {
                let header = &*array.headers.add(i);
                (text(header.key).to_ascii_lowercase(), text(header.value))
            })
            .collect();
        (shared(stream), headers, text(protocol))
    };
    let mut state = shared.lock();
    let Some(sender) = state.head.take() else {
        return;
    };
    let status = headers.iter().find(|(name, _)| name == ":status");
    let status = status.and_then(|(_, value)| value.parse().ok());
    let result = match status {
        Some(_) if !(protocol.starts_with("quic") || protocol.starts_with("h3")) => Err(
            io::Error::other(format!("the server answered over {protocol:?}, not HTTP/3")),
        ),
        Some(status) => Ok(Head { status, headers }),
        None => Err(io::Error::other("a response without a status")),
    };
    shared.start_read(&mut state, SMALL);
    // Nobody waits any longer: then the stream has been cancelled.
    let _ = sender.send(result);
}

/// # Safety
/// `s` is null or a valid C string.
unsafe fn text(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: just checked, and the caller vouches for the rest.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

unsafe extern "C" fn on_read_completed(stream: *mut ffi::Stream, _: *mut c_char, len: c_int) {
    // SAFETY: called by Cronet before the last callback.
    let shared = unsafe { shared(stream) };
    let mut state = shared.lock();
    state.read = match usize::try_from(len) {
        Ok(len) if (1..=state.read_buffer.len()).contains(&len) => Read::Ready(0..len),
        _ => Read::End,
    };
    wake(&mut state.reader);
}

unsafe extern "C" fn on_write_completed(stream: *mut ffi::Stream, _: *const c_char) {
    // SAFETY: called by Cronet before the last callback.
    let shared = unsafe { shared(stream) };
    let mut state = shared.lock();
    state.write = match state.write {
        Write::Ending | Write::Ended => Write::Ended,
        Write::Pending | Write::Idle => Write::Idle,
    };
    state.write_buffer = None;
    wake(&mut state.writer);
}

unsafe extern "C" fn on_datagrams_ready(stream: *mut ffi::Stream, max: c_int) {
    // SAFETY: called by Cronet before the last callback.
    let shared = unsafe { shared(stream) };
    shared.lock().datagrams.max = usize::try_from(max).unwrap_or(0);
}

unsafe extern "C" fn on_datagram_received(
    stream: *mut ffi::Stream,
    data: *const c_char,
    len: c_int,
) {
    if len < 0 || (len > 0 && data.is_null()) {
        return;
    }
    // SAFETY: called by Cronet before the last callback, with memory that is
    // valid during the call.
    let (shared, payload) = unsafe {
        let payload = match usize::try_from(len) {
            Ok(len @ 1..) => std::slice::from_raw_parts(data.cast::<u8>(), len),
            _ => &[],
        };
        (shared(stream), payload)
    };
    let mut state = shared.lock();
    let datagrams = &mut state.datagrams;
    let waiting = datagrams.received.data.len() + datagrams.received.sizes.len();
    // As much less as buffers are smaller when there is little memory.
    let most = MAX_WAITING / (LARGE / shared.meter.size(0));
    if waiting + payload.len() < most {
        datagrams.received.push(&[payload]);
        datagrams.count();
        wake(&mut datagrams.reader);
    }
}

unsafe extern "C" fn on_datagrams_sent(
    stream: *mut ffi::Stream,
    data: *const c_char,
    dropped: c_int,
) {
    // SAFETY: called by Cronet before the last callback.
    let shared = unsafe { shared(stream) };
    let mut state = shared.lock();
    state.datagrams.complete(data);
    if dropped > 0 {
        tracing::debug!("{dropped} datagrams do not fit");
    }
}

unsafe extern "C" fn on_succeeded(stream: *mut ffi::Stream) {
    // SAFETY: this is the last callback.
    unsafe { finish(stream, None) };
}

unsafe extern "C" fn on_failed(stream: *mut ffi::Stream, error: c_int) {
    // SAFETY: this is the last callback.
    unsafe { finish(stream, Some(error)) };
}

unsafe extern "C" fn on_canceled(stream: *mut ffi::Stream) {
    const ERR_ABORTED: c_int = -3;
    // SAFETY: this is the last callback.
    unsafe { finish(stream, Some(ERR_ABORTED)) };
}

/// Free Cronet's stream and its share of the state.
///
/// # Safety
/// Only for the last callback.
unsafe fn finish(stream: *mut ffi::Stream, failure: Option<c_int>) {
    // SAFETY: the reference count from `Stream::start`, given back once.
    let shared = unsafe { Arc::from_raw((*stream).annotation.cast::<Shared>()) };
    let mut state = shared.lock();
    state.stream = ptr::null_mut();
    state.datagrams.sending.clear();
    state.datagrams.count();
    state.write_buffer = None;
    state.failure = failure;
    if failure.is_none() && state.write == Write::Ending {
        state.write = Write::Ended;
    }
    // SAFETY: Cronet allows this in a callback and frees the stream after
    // it. Nobody can use it any more: the pointer is gone from the state.
    unsafe { (shared.api.stream_destroy)(stream) };
    if let Some(head) = state.head.take() {
        let _ = head.send(Err(state.broken()));
    }
    wake(&mut state.reader);
    wake(&mut state.writer);
    wake(&mut state.datagrams.reader);
    // The task that frees the stream is in the queue of this thread, so it
    // comes before whatever ends the engine.
    shared.count.leave();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepted_batches_live_until_their_own_completion() {
        let meter = Arc::default();
        let mut state = DatagramState::new(&meter);
        for _ in 0..MAX_SENDING {
            state.submitted(vec![0], 0);
        }
        assert!(state.sending.is_empty());
        let (a, b) = (vec![1], vec![2]);
        let (pa, pb) = (a.as_ptr().cast(), b.as_ptr().cast());
        state.submitted(a, 1);
        state.submitted(b, 1);
        state.complete(pb);
        state.complete(ptr::null());
        assert_eq!(state.sending.len(), 1);
        assert_eq!(state.sending[0], [1]);
        assert_eq!(meter.stats().buffered, 1);
        state.complete(pa);
        assert!(state.sending.is_empty());
    }

    #[test]
    fn batches_cover_exactly_the_borrowed_buffer() {
        assert_eq!(batch_sizes(4, vec![1, 0, 3]), Some(vec![1, 0, 3]));
        assert!(batch_sizes(2, vec![1, 2]).is_none());
        assert!(batch_sizes(4, vec![1, 2]).is_none());
        assert!(batch_sizes(usize::MAX, vec![usize::MAX]).is_none());
    }
}
