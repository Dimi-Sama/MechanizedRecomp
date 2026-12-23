//! Small system libraries.

use super::Library;
use crate::once;

/// Modules are linked before the program starts or are written for the host, so there is nothing left to load. A
/// function of a module that is missing still stops the program when it is called.
pub const SYSMODULE: Library = &[
    ("cellSysmoduleInitialize", |_| 0),
    ("cellSysmoduleLoadModule", |_| 0),
    ("cellSysmoduleUnloadModule", |_| 0),
    ("cellSysmoduleIsLoaded", |_| 0),
];

/// Hooks for Sony's profiler, which is not there on a retail console either.
pub const LIBPROF: Library = &[
    ("cellUserTraceRegister", |_| {
        once!("user trace hooks are ignored, as without a profiler");
        0
    }),
    ("cellUserTraceUnregister", |_| 0),
];

/// "Not on a fiber": the game does not use them, and the job queue only asks.
pub const FIBER: Library = &[("cellFiberPpuSelf", |_| 0)];
