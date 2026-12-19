use regex::{Regex, escape};
use std::{
    fmt,
    io::BufRead,
    ops::Range,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Type {
    Tag,
    Group,
    Ref,
    File,
    Dir,
}

#[derive(Clone, Debug)]
pub struct Directive {
    pub r#type: Type,
    pub label: String,
    pub path: PathBuf,
    pub line_number: usize,
}

// Sometimes we need to be able to print a directive.
impl fmt::Display for Directive {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "[{}:{}] @ {}:{}",
            match self.r#type {
                Type::Tag => "tag",
                Type::Group => "group",
                Type::Ref => "ref",
                Type::File => "file",
                Type::Dir => "dir",
            },
            self.label,
            self.path.display(),
            self.line_number,
        )
    }
}

#[derive(Clone, Debug)]
pub struct Directives {
    pub tags: Vec<Directive>,
    pub groups: Vec<Directive>,
    pub refs: Vec<Directive>,
    pub files: Vec<Directive>,
    pub dirs: Vec<Directive>,
}

// A directive paired with the byte range of its label within the line. The LSP server uses this
// to compute diagnostic and navigation ranges.
#[derive(Clone, Debug)]
pub struct SpannedDirective {
    pub directive: Directive,
    pub label_span: Range<usize>,
}

// `SpannedDirective` can stand in for the `Directive` it wraps, which lets the validation
// functions work with either type.
impl std::borrow::Borrow<Directive> for SpannedDirective {
    fn borrow(&self) -> &Directive {
        &self.directive
    }
}

#[derive(Clone, Debug)]
pub struct SpannedDirectives {
    pub tags: Vec<SpannedDirective>,
    pub groups: Vec<SpannedDirective>,
    pub refs: Vec<SpannedDirective>,
    pub files: Vec<SpannedDirective>,
    pub dirs: Vec<SpannedDirective>,
}

// This function compiles a regular expression for matching a directive.
pub fn compile_directive_regex(sigil: &str) -> Regex {
    Regex::new(&format!(
        "(?i)\\[\\s*{}\\s*:\\s*([^\\]]*?)\\s*\\]",
        escape(sigil),
    ))
    .unwrap() // Safe by manual inspection
}

// This helper invokes `f` for every directive in the file, passing the directive type, the
// trimmed label, the byte range of the label within the line, and the 1-based line number.
fn for_each_directive<R: BufRead>(
    tag_regex: &Regex,
    group_regex: &Regex,
    ref_regex: &Regex,
    file_regex: &Regex,
    dir_regex: &Regex,
    reader: R,
    mut f: impl FnMut(Type, &str, Range<usize>, usize),
) {
    let regexes = [
        (tag_regex, Type::Tag),
        (group_regex, Type::Group),
        (ref_regex, Type::Ref),
        (file_regex, Type::File),
        (dir_regex, Type::Dir),
    ];

    for (line_number, line_result) in reader.lines().enumerate() {
        if let Ok(line) = line_result {
            for (regex, r#type) in regexes {
                for captures in regex.captures_iter(&line) {
                    // The `unwrap` is safe because the label capture group always participates.
                    let label_match = captures.get(1).unwrap();
                    f(
                        r#type,
                        label_match.as_str(),
                        label_match.range(),
                        line_number + 1,
                    );
                }
            }
        }
    }
}

// This function returns all the directives in a file for a given type.
pub fn parse<R: BufRead>(
    tag_regex: &Regex,
    group_regex: &Regex,
    ref_regex: &Regex,
    file_regex: &Regex,
    dir_regex: &Regex,
    path: &Path,
    reader: R,
) -> Directives {
    let mut directives = Directives {
        tags: Vec::new(),
        groups: Vec::new(),
        refs: Vec::new(),
        files: Vec::new(),
        dirs: Vec::new(),
    };

    for_each_directive(
        tag_regex,
        group_regex,
        ref_regex,
        file_regex,
        dir_regex,
        reader,
        |r#type, label, _label_span, line_number| {
            let directive = Directive {
                r#type,
                label: label.to_owned(),
                path: path.to_owned(),
                line_number,
            };
            match r#type {
                Type::Tag => directives.tags.push(directive),
                Type::Group => directives.groups.push(directive),
                Type::Ref => directives.refs.push(directive),
                Type::File => directives.files.push(directive),
                Type::Dir => directives.dirs.push(directive),
            }
        },
    );

    directives
}

// Like `parse`, but also records the byte range of each label within its line.
pub fn parse_spanned<R: BufRead>(
    tag_regex: &Regex,
    group_regex: &Regex,
    ref_regex: &Regex,
    file_regex: &Regex,
    dir_regex: &Regex,
    path: &Path,
    reader: R,
) -> SpannedDirectives {
    let mut directives = SpannedDirectives {
        tags: Vec::new(),
        groups: Vec::new(),
        refs: Vec::new(),
        files: Vec::new(),
        dirs: Vec::new(),
    };

    for_each_directive(
        tag_regex,
        group_regex,
        ref_regex,
        file_regex,
        dir_regex,
        reader,
        |r#type, label, label_span, line_number| {
            let spanned = SpannedDirective {
                directive: Directive {
                    r#type,
                    label: label.to_owned(),
                    path: path.to_owned(),
                    line_number,
                },
                label_span,
            };
            match r#type {
                Type::Tag => directives.tags.push(spanned),
                Type::Group => directives.groups.push(spanned),
                Type::Ref => directives.refs.push(spanned),
                Type::File => directives.files.push(spanned),
                Type::Dir => directives.dirs.push(spanned),
            }
        },
    );

    directives
}

#[cfg(test)]
mod tests {
    use crate::directive::{Type, compile_directive_regex, parse, parse_spanned};
    use std::path::Path;

    #[test]
    fn parse_empty() {
        let path = Path::new("file.rs").to_owned();
        let contents = b"" as &[u8];

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents,
        );

        assert!(directives.tags.is_empty());
        assert!(directives.groups.is_empty());
        assert!(directives.refs.is_empty());
        assert!(directives.files.is_empty());
        assert!(directives.dirs.is_empty());
    }

    #[test]
    fn parse_group_basic() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?group:label]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert!(directives.tags.is_empty());
        assert_eq!(directives.groups.len(), 1);
        assert_eq!(directives.groups[0].r#type, Type::Group);
        assert_eq!(directives.groups[0].label, "label");
        assert_eq!(directives.groups[0].path, path);
        assert_eq!(directives.groups[0].line_number, 1);
        assert!(directives.refs.is_empty());
        assert!(directives.files.is_empty());
        assert!(directives.dirs.is_empty());
    }

    #[test]
    fn parse_tag_basic() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?tag:label]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert_eq!(directives.tags.len(), 1);
        assert_eq!(directives.tags[0].r#type, Type::Tag);
        assert_eq!(directives.tags[0].label, "label");
        assert_eq!(directives.tags[0].path, path);
        assert_eq!(directives.tags[0].line_number, 1);
        assert!(directives.refs.is_empty());
        assert!(directives.files.is_empty());
        assert!(directives.dirs.is_empty());
    }

    #[test]
    fn parse_spanned_basic() {
        let path = Path::new("file.rs").to_owned();
        // The label `foo` starts at byte offset 8 within the line. The `?` keeps Tagref from
        // seeing a real tag in this test file.
        let contents = "// [?tag:foo]\n".replace('?', "").into_bytes();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse_spanned(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert_eq!(directives.tags.len(), 1);
        assert_eq!(directives.tags[0].directive.label, "foo");
        assert_eq!(directives.tags[0].directive.line_number, 1);
        assert_eq!(directives.tags[0].label_span, 8..11);
    }

    #[test]
    fn parse_ref_basic() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?ref:label]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert!(directives.tags.is_empty());
        assert_eq!(directives.refs.len(), 1);
        assert_eq!(directives.refs[0].r#type, Type::Ref);
        assert_eq!(directives.refs[0].label, "label");
        assert_eq!(directives.refs[0].path, path);
        assert_eq!(directives.refs[0].line_number, 1);
        assert!(directives.files.is_empty());
        assert!(directives.dirs.is_empty());
    }

    #[test]
    fn parse_file_basic() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?file:foo/bar/baz.txt]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert!(directives.tags.is_empty());
        assert!(directives.refs.is_empty());
        assert_eq!(directives.files.len(), 1);
        assert_eq!(directives.files[0].r#type, Type::File);
        assert_eq!(directives.files[0].label, "foo/bar/baz.txt");
        assert_eq!(directives.files[0].path, path);
        assert_eq!(directives.files[0].line_number, 1);
        assert!(directives.dirs.is_empty());
    }

    #[test]
    fn parse_dir_basic() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?dir:foo/bar/baz]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert!(directives.tags.is_empty());
        assert!(directives.refs.is_empty());
        assert!(directives.files.is_empty());
        assert_eq!(directives.dirs.len(), 1);
        assert_eq!(directives.dirs[0].r#type, Type::Dir);
        assert_eq!(directives.dirs[0].label, "foo/bar/baz");
        assert_eq!(directives.dirs[0].path, path);
        assert_eq!(directives.dirs[0].line_number, 1);
    }

    #[test]
    fn parse_multiple_per_line() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?tag:label][?ref:label][?file:foo/bar/baz.txt][?dir:foo/bar/baz]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert_eq!(directives.tags.len(), 1);
        assert_eq!(directives.tags[0].r#type, Type::Tag);
        assert_eq!(directives.tags[0].label, "label");
        assert_eq!(directives.tags[0].path, path);
        assert_eq!(directives.tags[0].line_number, 1);

        assert_eq!(directives.refs.len(), 1);
        assert_eq!(directives.refs[0].r#type, Type::Ref);
        assert_eq!(directives.refs[0].label, "label");
        assert_eq!(directives.refs[0].path, path);
        assert_eq!(directives.refs[0].line_number, 1);

        assert_eq!(directives.files.len(), 1);
        assert_eq!(directives.files[0].r#type, Type::File);
        assert_eq!(directives.files[0].label, "foo/bar/baz.txt");
        assert_eq!(directives.files[0].path, path);
        assert_eq!(directives.files[0].line_number, 1);

        assert_eq!(directives.dirs.len(), 1);
        assert_eq!(directives.dirs[0].r#type, Type::Dir);
        assert_eq!(directives.dirs[0].label, "foo/bar/baz");
        assert_eq!(directives.dirs[0].path, path);
        assert_eq!(directives.dirs[0].line_number, 1);
    }

    #[test]
    fn parse_multiple_lines() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?tag:label]
      [?ref:label]
      [?file:foo/bar/baz.txt]
      [?dir:foo/bar/baz]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert_eq!(directives.tags.len(), 1);
        assert_eq!(directives.tags[0].r#type, Type::Tag);
        assert_eq!(directives.tags[0].label, "label");
        assert_eq!(directives.tags[0].path, path);
        assert_eq!(directives.tags[0].line_number, 1);

        assert_eq!(directives.refs.len(), 1);
        assert_eq!(directives.refs[0].r#type, Type::Ref);
        assert_eq!(directives.refs[0].label, "label");
        assert_eq!(directives.refs[0].path, path);
        assert_eq!(directives.refs[0].line_number, 2);

        assert_eq!(directives.files.len(), 1);
        assert_eq!(directives.files[0].r#type, Type::File);
        assert_eq!(directives.files[0].label, "foo/bar/baz.txt");
        assert_eq!(directives.files[0].path, path);
        assert_eq!(directives.files[0].line_number, 3);

        assert_eq!(directives.dirs.len(), 1);
        assert_eq!(directives.dirs[0].r#type, Type::Dir);
        assert_eq!(directives.dirs[0].label, "foo/bar/baz");
        assert_eq!(directives.dirs[0].path, path);
        assert_eq!(directives.dirs[0].line_number, 4);
    }

    #[test]
    fn parse_whitespace() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [  ?tag   :  foo  bar               ]
      [  ?ref   :  foo  bar               ]
      [  ?file  :  foo  bar/baz  qux.txt  ]
      [  ?dir   :  foo  bar/baz  qux      ]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert_eq!(directives.tags.len(), 1);
        assert_eq!(directives.tags[0].r#type, Type::Tag);
        assert_eq!(directives.tags[0].label, "foo  bar");
        assert_eq!(directives.tags[0].path, path);
        assert_eq!(directives.tags[0].line_number, 1);

        assert_eq!(directives.refs.len(), 1);
        assert_eq!(directives.refs[0].r#type, Type::Ref);
        assert_eq!(directives.refs[0].label, "foo  bar");
        assert_eq!(directives.refs[0].path, path);
        assert_eq!(directives.refs[0].line_number, 2);

        assert_eq!(directives.files.len(), 1);
        assert_eq!(directives.files[0].r#type, Type::File);
        assert_eq!(directives.files[0].label, "foo  bar/baz  qux.txt");
        assert_eq!(directives.files[0].path, path);
        assert_eq!(directives.files[0].line_number, 3);

        assert_eq!(directives.dirs.len(), 1);
        assert_eq!(directives.dirs[0].r#type, Type::Dir);
        assert_eq!(directives.dirs[0].label, "foo  bar/baz  qux");
        assert_eq!(directives.dirs[0].path, path);
        assert_eq!(directives.dirs[0].line_number, 4);
    }

    #[test]
    fn parse_case() {
        let path = Path::new("file.rs").to_owned();
        let contents = r"
      [?tag:label]
      [?TAG:LABEL]
      [?ref:label]
      [?REF:LABEL]
      [?file:foo/bar/baz.txt]
      [?FILE:FOO/BAR/BAZ.TXT]
      [?dir:foo/bar/baz]
      [?DIR:FOO/BAR/BAZ]
    "
        .trim()
        .replace('?', "")
        .as_bytes()
        .to_owned();

        let tag_regex = compile_directive_regex("tag");
        let group_regex = compile_directive_regex("group");
        let ref_regex = compile_directive_regex("ref");
        let file_regex = compile_directive_regex("file");
        let dir_regex = compile_directive_regex("dir");

        let directives = parse(
            &tag_regex,
            &group_regex,
            &ref_regex,
            &file_regex,
            &dir_regex,
            &path,
            contents.as_ref(),
        );

        assert_eq!(directives.tags.len(), 2);
        assert_eq!(directives.tags[0].r#type, Type::Tag);
        assert_eq!(directives.tags[0].label, "label");
        assert_eq!(directives.tags[0].path, path);
        assert_eq!(directives.tags[0].line_number, 1);
        assert_eq!(directives.tags[1].r#type, Type::Tag);
        assert_eq!(directives.tags[1].label, "LABEL");
        assert_eq!(directives.tags[1].path, path);
        assert_eq!(directives.tags[1].line_number, 2);

        assert_eq!(directives.refs.len(), 2);
        assert_eq!(directives.refs[0].r#type, Type::Ref);
        assert_eq!(directives.refs[0].label, "label");
        assert_eq!(directives.refs[0].path, path);
        assert_eq!(directives.refs[0].line_number, 3);
        assert_eq!(directives.refs[1].r#type, Type::Ref);
        assert_eq!(directives.refs[1].label, "LABEL");
        assert_eq!(directives.refs[1].path, path);
        assert_eq!(directives.refs[1].line_number, 4);

        assert_eq!(directives.files.len(), 2);
        assert_eq!(directives.files[0].r#type, Type::File);
        assert_eq!(directives.files[0].label, "foo/bar/baz.txt");
        assert_eq!(directives.files[0].path, path);
        assert_eq!(directives.files[0].line_number, 5);
        assert_eq!(directives.files[1].r#type, Type::File);
        assert_eq!(directives.files[1].label, "FOO/BAR/BAZ.TXT");
        assert_eq!(directives.files[1].path, path);
        assert_eq!(directives.files[1].line_number, 6);

        assert_eq!(directives.dirs.len(), 2);
        assert_eq!(directives.dirs[0].r#type, Type::Dir);
        assert_eq!(directives.dirs[0].label, "foo/bar/baz");
        assert_eq!(directives.dirs[0].path, path);
        assert_eq!(directives.dirs[0].line_number, 7);
        assert_eq!(directives.dirs[1].r#type, Type::Dir);
        assert_eq!(directives.dirs[1].label, "FOO/BAR/BAZ");
        assert_eq!(directives.dirs[1].path, path);
        assert_eq!(directives.dirs[1].line_number, 8);
    }
}
