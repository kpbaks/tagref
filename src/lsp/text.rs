use crate::directive::SpannedDirective;
use std::path::{Path, PathBuf};
use tower_lsp_server::ls_types::{Position, Range, Uri};

// Converts an absolute path to a `file://` URI.
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    Uri::from_file_path(path)
}

// Converts a URI to an absolute path. Returns `None` for non-`file` URIs.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    if uri.scheme().as_str() != "file" {
        return None;
    }
    uri.to_file_path().map(std::borrow::Cow::into_owned)
}

// Computes the number of UTF-16 code units in `text`, which is what LSP positions use.
fn utf16_len(text: &str) -> u32 {
    u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX)
}

// Converts a byte offset within `line` to an LSP `Position` character (UTF-16 code units).
pub fn character_of(line: &str, byte_offset: usize) -> u32 {
    let prefix = line.get(..byte_offset).unwrap_or(line);
    utf16_len(prefix)
}

// Computes the LSP `Range` of a directive's label, given the full text of the file it appears in.
// Returns `None` if the line number or byte range is out of bounds.
pub fn label_range(text: &str, directive: &SpannedDirective) -> Option<Range> {
    let line_number = directive.directive.line_number.checked_sub(1)?;
    let line = text.lines().nth(line_number)?;
    let span = &directive.label_span;
    if span.end > line.len()
        || !line.is_char_boundary(span.start)
        || !line.is_char_boundary(span.end)
    {
        return None;
    }
    Some(Range {
        start: Position {
            line: u32::try_from(line_number).ok()?,
            character: character_of(line, span.start),
        },
        end: Position {
            line: u32::try_from(line_number).ok()?,
            character: character_of(line, span.end),
        },
    })
}

// Returns true if `position` falls within the label `range`.
pub fn range_contains(range: &Range, position: Position) -> bool {
    (position.line, position.character) >= (range.start.line, range.start.character)
        && (position.line, position.character) <= (range.end.line, range.end.character)
}

// Extracts the text of the line containing `position` from a document.
pub fn line_at(text: &str, position: Position) -> Option<&str> {
    text.lines().nth(usize::try_from(position.line).ok()?)
}

#[cfg(test)]
mod tests {
    use super::{character_of, label_range, line_at, range_contains, uri_to_path};
    use crate::directive::{Directive, SpannedDirective, Type};
    use std::path::Path;
    use tower_lsp_server::ls_types::{Position, Range as LspRange, Uri};

    #[test]
    fn character_of_utf16() {
        // "é" is one UTF-16 code unit but two bytes in UTF-8.
        assert_eq!(character_of("éx", 2), 1);
        // "𝄞" is two UTF-16 code units (a surrogate pair) and four bytes in UTF-8.
        assert_eq!(character_of("𝄞x", 4), 2);
        assert_eq!(character_of("ab", 2), 2);
    }

    #[test]
    fn label_range_basic() {
        let text = "let x = 1; // abcd\n";
        let spanned = SpannedDirective {
            directive: Directive {
                r#type: Type::Tag,
                label: "foo".to_owned(),
                path: Path::new("file.rs").to_owned(),
                line_number: 1,
            },
            label_span: 15..18,
        };
        let range = label_range(text, &spanned).unwrap();
        assert_eq!(range.start, Position::new(0, 15));
        assert_eq!(range.end, Position::new(0, 18));
    }

    #[test]
    fn label_range_out_of_bounds() {
        let text = "short\n";
        let spanned = SpannedDirective {
            directive: Directive {
                r#type: Type::Tag,
                label: "foo".to_owned(),
                path: Path::new("file.rs").to_owned(),
                line_number: 5,
            },
            label_span: 0..3,
        };
        assert!(label_range(text, &spanned).is_none());
    }

    #[test]
    fn contains_and_line() {
        let range = LspRange::new(Position::new(1, 2), Position::new(1, 5));
        assert!(range_contains(&range, Position::new(1, 3)));
        assert!(!range_contains(&range, Position::new(1, 6)));
        assert_eq!(line_at("a\nb\nc", Position::new(1, 0)), Some("b"));
    }

    #[test]
    fn uri_roundtrip() {
        let uri = Uri::from_file_path("/tmp/some dir/file.rs").unwrap();
        assert_eq!(
            uri_to_path(&uri),
            Some(Path::new("/tmp/some dir/file.rs").to_owned())
        );
        assert_eq!(uri.as_str(), "file:///tmp/some%20dir/file.rs");
    }
}
