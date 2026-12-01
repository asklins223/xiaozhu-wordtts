use std::fmt;

#[derive(Debug)]
pub(super) enum ErrorKind {
    InvalidInput,
    NotFound,
    Conflict,
    UploadLimit,
    Internal,
}

#[derive(Debug)]
pub(super) struct ServiceError {
    pub(super) kind: ErrorKind,
    pub(super) message: String,
}

impl ServiceError {
    fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidInput, message)
    }

    pub(super) fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, message)
    }

    pub(super) fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Conflict, message)
    }

    pub(super) fn too_large() -> Self {
        Self::upload_limit("文件超过 300 MB")
    }

    pub(super) fn upload_limit(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::UploadLimit, message)
    }

    pub(super) fn internal(error: impl fmt::Display) -> Self {
        eprintln!("后端错误：{error}");
        Self::new(ErrorKind::Internal, "处理失败，请重试")
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}
