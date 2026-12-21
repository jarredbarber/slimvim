use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("clipboard unavailable: {0}")]
    Unavailable(String),
    #[error("clipboard operation failed: {0}")]
    Operation(String),
}

pub trait ClipboardBackend: Send {
    fn get_text(&mut self) -> Result<String, ClipboardError>;
    fn set_text(&mut self, text: &str) -> Result<(), ClipboardError>;
}

/// Native OS clipboard adapter backed by `arboard` (`NSPasteboard` on macOS).
pub struct SystemClipboard {
    inner: arboard::Clipboard,
}

impl SystemClipboard {
    pub fn new() -> Result<Self, ClipboardError> {
        let inner = arboard::Clipboard::new()
            .map_err(|err| ClipboardError::Unavailable(err.to_string()))?;
        Ok(Self { inner })
    }
}

impl ClipboardBackend for SystemClipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        self.inner
            .get_text()
            .map_err(|err| ClipboardError::Operation(err.to_string()))
    }

    fn set_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        self.inner
            .set_text(text.to_owned())
            .map_err(|err| ClipboardError::Operation(err.to_string()))
    }
}

/// In-memory clipboard fallback used in headless tests or environments without a pasteboard server.
#[derive(Debug, Default)]
pub struct MemoryClipboard {
    text: String,
}

impl ClipboardBackend for MemoryClipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        Ok(self.text.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        self.text = text.to_owned();
        Ok(())
    }
}

pub struct ClipboardAdapter {
    backend: Box<dyn ClipboardBackend>,
}

impl ClipboardAdapter {
    #[must_use]
    pub fn new(backend: Box<dyn ClipboardBackend>) -> Self {
        Self { backend }
    }

    #[must_use]
    pub fn new_system_or_memory() -> Self {
        match SystemClipboard::new() {
            Ok(sys) => Self::new(Box::new(sys)),
            Err(err) => {
                tracing::warn!("falling back to in-memory clipboard: {err}");
                Self::new(Box::new(MemoryClipboard::default()))
            }
        }
    }

    pub fn get_text(&mut self) -> Result<String, ClipboardError> {
        self.backend.get_text()
    }

    pub fn set_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        self.backend.set_text(text)
    }
}
