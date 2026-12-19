use crate::directive::Directive;
use std::{borrow::Borrow, fmt};

// The category of a validation failure. The CLI prints `message`, while the LSP server maps `kind`
// to a short diagnostic message and uses `directives` for locations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    DuplicateTag,
    SingletonGroup,
    TargetCollision,
    DanglingReference,
    FileReference,
    DirReference,
}

// A single validation failure. `directives` holds every directive involved in the failure, which
// is what the LSP server needs to place diagnostics. `D` is `Directive` for the CLI and
// `SpannedDirective` for the LSP server.
#[derive(Clone, Debug)]
pub struct CheckError<D = Directive> {
    pub kind: ErrorKind,
    pub directives: Vec<D>,
    pub message: String,
}

// Printing a check error yields the same text the CLI has always produced.
impl<D: Borrow<Directive>> fmt::Display for CheckError<D> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}
