//! The parts of Cronet's C API that the client uses.
//!
//! Declared after `bidirectional_stream_c.h`, `cronet.idl_c.h` and
//! `cronet_c.h` of the Chromium project, as extended by naiveproxy forks
//! that build libcronet.

use std::ffi::{c_char, c_int, c_void};

use libloading::Library;

/// An object of Cronet's that is only handled by pointer.
#[repr(C)]
#[derive(Debug)]
pub struct Opaque {
    _private: [u8; 0],
}

/// `bidirectional_stream`: `annotation` is ours, the rest Cronet's.
#[repr(C)]
#[derive(Debug)]
pub struct Stream {
    pub obj: *mut c_void,
    pub annotation: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct Header {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
#[derive(Debug)]
pub struct HeaderArray {
    pub count: usize,
    pub capacity: usize,
    pub headers: *const Header,
}

#[repr(C)]
#[derive(Debug)]
pub struct Callbacks {
    pub on_stream_ready: extern "C" fn(*mut Stream),
    pub on_response_headers_received:
        unsafe extern "C" fn(*mut Stream, *const HeaderArray, *const c_char),
    pub on_read_completed: unsafe extern "C" fn(*mut Stream, *mut c_char, c_int),
    pub on_write_completed: unsafe extern "C" fn(*mut Stream, *const c_char),
    pub on_response_trailers_received: extern "C" fn(*mut Stream, *const HeaderArray),
    pub on_succeeded: unsafe extern "C" fn(*mut Stream),
    pub on_failed: unsafe extern "C" fn(*mut Stream, c_int),
    pub on_canceled: unsafe extern "C" fn(*mut Stream),
}

macro_rules! api {
    ($($field:ident = $symbol:literal: fn($($argument:ty),*) $(-> $result:ty)?;)*) => {
        /// Entry points, valid as long as the library is loaded.
        #[derive(Debug, Clone, Copy)]
        pub struct Api {
            $(pub $field: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }

        impl Api {
            /// # Safety
            /// Symbols of these names must have these types: `library` is a
            /// libcronet.
            pub unsafe fn load(library: &Library) -> Result<Self, libloading::Error> {
                Ok(Self {
                    // SAFETY: the caller vouches for the types.
                    $($field: *unsafe { library.get($symbol) }?,)*
                })
            }
        }
    };
}

api! {
    engine_create = b"Cronet_Engine_Create\0": fn() -> *mut Opaque;
    engine_destroy = b"Cronet_Engine_Destroy\0": fn(*mut Opaque);
    engine_start = b"Cronet_Engine_StartWithParams\0": fn(*mut Opaque, *mut Opaque) -> c_int;
    engine_shutdown = b"Cronet_Engine_Shutdown\0": fn(*mut Opaque) -> c_int;
    engine_streams = b"Cronet_Engine_GetStreamEngine\0": fn(*mut Opaque) -> *mut Opaque;
    engine_version = b"Cronet_Engine_GetVersionString\0": fn(*mut Opaque) -> *const c_char;
    params_create = b"Cronet_EngineParams_Create\0": fn() -> *mut Opaque;
    params_destroy = b"Cronet_EngineParams_Destroy\0": fn(*mut Opaque);
    params_check_result = b"Cronet_EngineParams_enable_check_result_set\0": fn(*mut Opaque, bool);
    params_quic = b"Cronet_EngineParams_enable_quic_set\0": fn(*mut Opaque, bool);
    params_http2 = b"Cronet_EngineParams_enable_http2_set\0": fn(*mut Opaque, bool);
    params_experimental = b"Cronet_EngineParams_experimental_options_set\0":
        fn(*mut Opaque, *const c_char);
    params_add_hint = b"Cronet_EngineParams_quic_hints_add\0": fn(*mut Opaque, *mut Opaque);
    hint_create = b"Cronet_QuicHint_Create\0": fn() -> *mut Opaque;
    hint_destroy = b"Cronet_QuicHint_Destroy\0": fn(*mut Opaque);
    hint_host = b"Cronet_QuicHint_host_set\0": fn(*mut Opaque, *const c_char);
    hint_port = b"Cronet_QuicHint_port_set\0": fn(*mut Opaque, i32);
    hint_alternate_port = b"Cronet_QuicHint_alternate_port_set\0": fn(*mut Opaque, i32);
    stream_create = b"bidirectional_stream_create\0":
        fn(*mut Opaque, *mut c_void, *const Callbacks) -> *mut Stream;
    stream_destroy = b"bidirectional_stream_destroy\0": fn(*mut Stream) -> c_int;
    stream_start = b"bidirectional_stream_start\0":
        fn(*mut Stream, *const c_char, c_int, *const c_char, *const HeaderArray, bool) -> c_int;
    stream_read = b"bidirectional_stream_read\0": fn(*mut Stream, *mut c_char, c_int) -> c_int;
    stream_write = b"bidirectional_stream_write\0":
        fn(*mut Stream, *const c_char, c_int, bool) -> c_int;
    stream_cancel = b"bidirectional_stream_cancel\0": fn(*mut Stream);
}

/// `bidirectional_stream_datagram_callback`.
#[repr(C)]
#[derive(Debug)]
pub struct DatagramCallbacks {
    pub on_datagrams_ready: unsafe extern "C" fn(*mut Stream, c_int),
    pub on_datagram_received: unsafe extern "C" fn(*mut Stream, *const c_char, c_int),
    pub on_datagrams_sent: unsafe extern "C" fn(*mut Stream, *const c_char, c_int),
}

/// Only libraries built from Kanade-Cronet have these.
#[derive(Debug, Clone, Copy)]
pub struct Datagrams {
    pub set_callbacks: unsafe extern "C" fn(*mut Stream, *const DatagramCallbacks),
    pub send: unsafe extern "C" fn(*mut Stream, *const c_char, *const c_int, c_int) -> c_int,
}

impl Datagrams {
    /// # Safety
    /// As for [`Api::load`].
    pub unsafe fn load(library: &Library) -> Result<Self, libloading::Error> {
        // SAFETY: the caller vouches for the types.
        unsafe {
            Ok(Self {
                set_callbacks: *library.get(b"bidirectional_stream_set_datagram_callback\0")?,
                send: *library.get(b"bidirectional_stream_send_datagrams\0")?,
            })
        }
    }
}

/// Only libraries built from the forks have these.
#[derive(Debug, Clone, Copy)]
pub struct Roots {
    pub create_verifier: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pub set_verifier: unsafe extern "C" fn(*mut Opaque, *mut c_void),
}

impl Roots {
    /// # Safety
    /// As for [`Api::load`].
    pub unsafe fn load(library: &Library) -> Result<Self, libloading::Error> {
        // SAFETY: the caller vouches for the types.
        unsafe {
            Ok(Self {
                create_verifier: *library.get(b"Cronet_CreateCertVerifierWithRootCerts\0")?,
                set_verifier: *library.get(b"Cronet_Engine_SetMockCertVerifierForTesting\0")?,
            })
        }
    }
}
