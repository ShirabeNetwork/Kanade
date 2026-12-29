//! Hands the log to a function of the program.

use std::ffi::{CString, c_char, c_void};
use std::fmt::{self, Write};
use std::sync::{Once, PoisonError, RwLock};

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

pub type Function = unsafe extern "C" fn(*mut c_void, i32, *const c_char);

struct Sink {
    level: LevelFilter,
    function: Function,
    context: *mut c_void,
}

// SAFETY: the pointer is only handed back to the function, which the header
// says is called on any thread, also on several at once.
unsafe impl Send for Sink {}
// SAFETY: as above.
unsafe impl Sync for Sink {}

/// Held while the function runs, so that replacing it waits for that.
static SINK: RwLock<Option<Sink>> = RwLock::new(None);

pub fn set(level: i32, function: Option<Function>, context: *mut c_void) {
    static ONCE: Once = Once::new();
    let level = match level {
        ..=0 => LevelFilter::OFF,
        1 => LevelFilter::ERROR,
        2 => LevelFilter::WARN,
        3 => LevelFilter::INFO,
        4.. => LevelFilter::DEBUG,
    };
    let sink = function.map(|function| Sink {
        level,
        function,
        context,
    });
    *SINK.write().unwrap_or_else(PoisonError::into_inner) = sink;
    // This library has a copy of `tracing` of its own, so nobody else can
    // have set another.
    ONCE.call_once(|| {
        let _ = tracing::subscriber::set_global_default(Log);
    });
    tracing::callsite::rebuild_interest_cache();
}

struct Log;

impl Subscriber for Log {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        // Not what the libraries below say.
        metadata.target().starts_with("kanade")
            && self.max_level_hint() >= Some((*metadata.level()).into())
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        let sink = SINK.read().unwrap_or_else(PoisonError::into_inner);
        Some(sink.as_ref().map_or(LevelFilter::OFF, |sink| sink.level))
    }

    fn event(&self, event: &Event<'_>) {
        let mut message = Message::default();
        event.record(&mut message);
        let text = CString::new(message.0.replace('\0', "?")).unwrap_or_default();
        let level = match *event.metadata().level() {
            Level::ERROR => 1,
            Level::WARN => 2,
            Level::INFO => 3,
            _ => 4,
        };
        let sink = SINK.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(sink) = &*sink {
            // SAFETY: the header says that the function may be called until
            // another is set, which waits for the lock that is held here.
            unsafe { (sink.function)(sink.context, level, text.as_ptr()) };
        }
    }

    // There are no spans in this program.
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// An event on one line.
#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let _ = if field.name() == "message" {
            write!(self.0, "{value:?}")
        } else {
            write!(self.0, " {field}={value:?}")
        };
    }
}
