//! Turns technical errors into messages a non-technical person can act on.

use salvage_core::SalvageError;

#[derive(Debug, Clone)]
pub struct UserError {
    pub title: String,
    pub message: String,
    /// Raw error text for support, shown in a collapsed section.
    pub details: String,
}

impl UserError {
    pub fn new(
        title: impl Into<String>,
        message: impl Into<String>,
        details: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            details: details.into(),
        }
    }

    pub fn from_salvage(what: &str, err: &SalvageError) -> Self {
        Self {
            title: format!("{what} did not work"),
            message: plain_message(what, err),
            details: format!("{err}\n\n{err:?}"),
        }
    }

    pub fn from_io(what: &str, err: &std::io::Error) -> Self {
        Self::new(
            format!("{what} did not work"),
            format!("{what} failed: {err}"),
            format!("{err:?}"),
        )
    }
}

/// The message to show for a rejected destination: the safety rule text, unprefixed.
pub fn verbatim(err: &SalvageError) -> String {
    match err {
        SalvageError::Unsafe(msg) | SalvageError::Other(msg) => msg.clone(),
        other => other.to_string(),
    }
}

fn plain_message(what: &str, err: &SalvageError) -> String {
    match err {
        SalvageError::Unsafe(msg) => msg.clone(),
        SalvageError::Cancelled => "The operation was stopped before it finished.".to_owned(),
        SalvageError::Disconnected => {
            "The drive was unplugged or stopped responding. Connect it again, \
             preferably to a different USB port, then start over from \"Choose source\". \
             A safety copy continues from where it stopped."
                .to_owned()
        }
        SalvageError::IoAt { .. } | SalvageError::Io(_) => format!(
            "{what} could not finish because the disk could not be read or written. \
             Check that it is still connected, then try again."
        ),
        SalvageError::NotThisFs(..) | SalvageError::Corrupt(_) => {
            "The file system on this drive is damaged in a way DriveSalvage could not work around."
                .to_owned()
        }
        SalvageError::Other(msg) => msg.clone(),
    }
}
