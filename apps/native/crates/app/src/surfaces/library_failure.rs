use pm_services::ServiceErrorCode;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Service(ServiceErrorCode),
    /// Preserve the kernel's diagnostic locally while retaining typed copy.
    Kernel {
        code: ServiceErrorCode,
        detail: String,
    },
    /// Inspectable technical reason, never used as product copy.
    Unsupported(&'static str),
    Stale,
    Busy,
    /// Rename refused: the project has work a session left without saving,
    /// which its next open offers to recover.
    UnsavedWork,
    /// Rename refused: the project is a file, renamed by opening it.
    RenameByOpening,
}

/// The copy for a service failure on `name`. Diagnostics never become copy.
pub fn service_copy(code: ServiceErrorCode, name: &str) -> (String, &'static str) {
    use ServiceErrorCode::*;
    match code {
        Offline => (
            "Powermove can’t connect.".into(),
            "Check your internet connection and try again.",
        ),
        NotFound => (
            format!("“{name}” can’t be found."),
            "It may have been moved or deleted.",
        ),
        TooLarge => (format!("“{name}” is too large to open."), ""),
        InvalidProject => (
            format!("“{name}” can’t be opened because it isn’t a Powermove project."),
            "",
        ),
        PermissionDenied => (
            format!("You don’t have permission to open “{name}”."),
            "Check its sharing and permissions in Finder.",
        ),
        DiskFull => (
            "There isn’t enough disk space.".into(),
            "Free some space and try again.",
        ),
        InvalidInput | InvalidData => (
            format!("“{name}” couldn’t be read."),
            "The file may be damaged.",
        ),
        Unavailable | Unknown => (
            "The operation couldn’t be completed.".into(),
            "Try again. If it keeps happening, choose Window ▸ Error Log for details.",
        ),
    }
}
