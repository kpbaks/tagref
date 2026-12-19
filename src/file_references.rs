use crate::{
    check_error::{CheckError, ErrorKind},
    directive::Directive,
    path_util::resolve_target_path,
};
use std::{borrow::Borrow, fs::metadata, path::Path};

// This function checks that file references actually point to files. It returns a vector of check
// errors.
pub fn check<D: Borrow<Directive> + Clone>(project_root: &Path, refs: &[D]) -> Vec<CheckError<D>> {
    let mut errors = Vec::<CheckError<D>>::new();

    for file in refs {
        let directive = file.borrow();
        // The `unwrap` is safe because `directive.path` should always exist in some parent
        // directory.
        match metadata(resolve_target_path(
            project_root,
            directive.path.parent().unwrap(),
            Path::new(&directive.label),
        )) {
            Ok(metadata) => {
                if !metadata.is_file() {
                    errors.push(CheckError {
                        kind: ErrorKind::FileReference,
                        directives: vec![file.clone()],
                        message: format!("{directive} does not point to a file."),
                    });
                }
            }
            Err(error) => {
                let error_string = error.to_string();
                errors.push(CheckError {
                    kind: ErrorKind::FileReference,
                    directives: vec![file.clone()],
                    message: format!("Error when validating {directive}: {error_string}"),
                });
            }
        }
    }

    errors
}
