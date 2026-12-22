//! The model child's network bound on macOS: there is none yet (kureha#221), so no model child
//! is started there. `Bound::for_bot` always fails, with the reason in the person's language, and
//! `Bound` holds a type with no value, so nothing can be handed a bound that does not hold.

use super::egress::Dial;
use crate::Error;

use std::io;
use std::os::fd::OwnedFd;
use std::sync::Arc;

/// The line startup prints, in the person's language (Japanese). `{hosts}` are the allowed hosts.
const CANNOT_BOUND: &str = "モデルの子プロセスのネットワークを、モデルの API ホスト（{hosts}）だけに絞れませんでした：macOS ではまだ絞る仕組みがありません。絞らずにはモデルを起動しないため、kureha bot を起動しません。";

#[derive(Debug, Clone, Copy)]
enum Never {}

/// The bound every model child of the bot runs under: none can be made on macOS.
#[derive(Debug, Clone)]
pub struct Bound(Never);

impl Bound {
    /// Always the startup error.
    pub fn for_bot(hosts: Vec<String>) -> Result<Bound, Error> {
        Err(Error::Io(io::Error::other(
            CANNOT_BOUND.replace("{hosts}", &hosts.join(", ")),
        )))
    }

    pub fn with_dial(self, _dial: Dial) -> Self {
        match self.0 {}
    }

    pub fn hosts(&self) -> &[String] {
        match self.0 {}
    }

    pub(crate) fn hosts_shared(&self) -> Arc<[String]> {
        match self.0 {}
    }

    pub(crate) fn dial(&self) -> Dial {
        match self.0 {}
    }

    pub(crate) fn for_child(&self) -> io::Result<(OwnedFd, ChildSide)> {
        match self.0 {}
    }
}

/// What a bounded child would run between fork and exec.
pub(crate) struct ChildSide(Never);

impl ChildSide {
    pub(crate) fn enter(&self) -> io::Result<()> {
        match self.0 {}
    }

    pub(crate) fn seal(&self) -> io::Result<()> {
        match self.0 {}
    }
}

/// No child hands over a relay socket on macOS.
pub(crate) fn take_listener(_ours: &OwnedFd) -> io::Result<OwnedFd> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}
