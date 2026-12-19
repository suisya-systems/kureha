use std::fmt;

/// What can go wrong while reading makiba's screen or recording it.
#[derive(Debug)]
pub enum Error {
    /// The own database refused a step.
    Sql(rusqlite::Error),
    /// The own database was written by a newer kureha: its schema version is above this one's.
    Schema(i64),
    /// A copy of the database could not be written.
    Backup(String),
    /// The screen output was not the JSON expected.
    Json(serde_json::Error),
    /// The screen output carries an interface version kureha was not written for.
    Interface(Option<i64>),
    /// The screen output has the interface kureha reads but no `"model"` part to read.
    NoModel,
    /// Running `makiba screen model` failed.
    Command(String),
    /// A file or process step failed.
    Io(std::io::Error),
    /// The bot's configuration is missing or wrong. Never holds the token.
    Config(String),
    /// The Discord gateway client failed.
    Gateway(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sql(e) => write!(f, "database: {e}"),
            Error::Schema(v) => write!(
                f,
                "database has schema version {v}; this kureha knows up to {}",
                crate::store::SCHEMA_VERSION
            ),
            Error::Backup(e) => write!(f, "backup failed: {e}"),
            Error::Json(e) => write!(f, "screen output is not the expected JSON: {e}"),
            Error::Interface(Some(v)) => write!(
                f,
                "screen output has interface {v}; kureha reads interfaces {} and {}",
                crate::screen::INTERFACES[0],
                crate::screen::INTERFACES[1]
            ),
            Error::Interface(None) => write!(f, "screen output has no interface version"),
            Error::NoModel => write!(
                f,
                "screen output has interface {a} or {b} but no \"model\" part; kureha reads {{\"interface\": {a} or {b}, \"model\": {{...}}}}",
                a = crate::screen::INTERFACES[0],
                b = crate::screen::INTERFACES[1]
            ),
            Error::Command(e) => write!(f, "makiba screen model failed: {e}"),
            Error::Io(e) => write!(f, "{e}"),
            Error::Config(e) => write!(f, "configuration: {e}"),
            Error::Gateway(e) => write!(f, "discord: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sql(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
