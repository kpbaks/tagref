use crate::{
    check_error::{CheckError, ErrorKind},
    directive::Directive,
};
use std::{borrow::Borrow, collections::HashMap, fmt::Write};

// [dir:.mitos/]
// [file:./count.rs]

// This function checks that every group has at least two members. It returns a vector of check
// errors.
pub fn check<D: Borrow<Directive> + Clone>(groups: &HashMap<String, Vec<D>>) -> Vec<CheckError<D>> {
    let mut errors = Vec::<CheckError<D>>::new();

    for (label, members) in groups {
        if members.len() < 2 {
            let mut message = String::new();
            let _ = writeln!(message, "Group `{label}` has only one member:");
            for member in members {
                let _ = writeln!(message, "  {}", member.borrow());
            }
            errors.push(CheckError {
                kind: ErrorKind::SingletonGroup,
                directives: members.clone(),
                message,
            });
        }
    }

    errors
}

#[cfg(test)]
mod tests {
    use crate::{
        directive::{Directive, Type},
        groups::check,
    };
    use std::{collections::HashMap, path::Path};

    // This helper constructs a group member for the validation tests.
    fn member(label: &str, line_number: usize) -> Directive {
        Directive {
            r#type: Type::Group,
            label: label.to_owned(),
            path: Path::new("file.rs").to_owned(),
            line_number,
        }
    }

    #[test]
    fn check_empty() {
        // Ensure an empty collection has no invalid groups.
        assert!(check::<Directive>(&HashMap::new()).is_empty());
    }

    #[test]
    fn check_valid() {
        // Construct a group containing the required two members.
        let groups = HashMap::from([(
            "group".to_owned(),
            vec![member("group", 1), member("group", 2)],
        )]);

        // Ensure the multi-member group is valid.
        assert!(check(&groups).is_empty());
    }

    #[test]
    fn check_singleton() {
        // Construct a group with only one member.
        let singleton = member("group", 1);
        let groups = HashMap::from([("group".to_owned(), vec![singleton.clone()])]);
        let errors = check(&groups);

        // Ensure the diagnostic identifies both the group and its member.
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0]
                .message
                .contains("Group `group` has only one member")
        );
        assert!(errors[0].message.contains(&singleton.to_string()));
    }
}
