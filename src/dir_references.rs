use crate::{
    check_error::{CheckError, ErrorKind},
    directive::Directive,
    path_util::resolve_target_path,
};
use std::{borrow::Borrow, fs::metadata, path::Path};

// This function checks that directory references actually point to directories. It returns a
// vector of check errors.
pub fn check<D: Borrow<Directive> + Clone>(project_root: &Path, refs: &[D]) -> Vec<CheckError<D>> {
    let mut errors = Vec::<CheckError<D>>::new();

    for dir in refs {
        let directive = dir.borrow();
        // The `unwrap` is safe because `directive.path` should always exist in some parent
        // directory.
        match metadata(resolve_target_path(
            project_root,
            directive.path.parent().unwrap(),
            Path::new(&directive.label),
        )) {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    errors.push(CheckError {
                        kind: ErrorKind::DirReference,
                        directives: vec![dir.clone()],
                        message: format!("{directive} does not point to a directory."),
                    });
                }
            }
            Err(error) => {
                let error_string = error.to_string();
                errors.push(CheckError {
                    kind: ErrorKind::DirReference,
                    directives: vec![dir.clone()],
                    message: format!("Error when validating {directive}: {error_string}"),
                });
            }
        }
    }

    errors
}
