//! Process exit codes (spec §7).
//!
//! - 0 = ok
//! - 1 = errore nella pipeline
//! - 2 = uso/URL non valido
//! - 3 = dipendenze mancanti (es. ffmpeg)

/// Process exit code, mirroring the spec's contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Ok = 0,
    PipelineError = 1,
    UsageError = 2,
    MissingDependency = 3,
}

impl ExitCode {
    /// Map to the numeric exit code.
    pub fn as_code(self) -> i32 {
        self as i32
    }
}
