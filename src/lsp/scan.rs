use crate::{
    check_error::{CheckError, ErrorKind},
    directive::{SpannedDirective, Type},
    lsp::{
        state::{Index, State},
        text::{label_range, path_to_uri, uri_to_path},
    },
    walk,
};
use std::{
    collections::{HashMap, HashSet},
    io::BufReader,
    path::Path,
    sync::{Arc, Mutex},
};
use tower_lsp_server::{
    Client,
    ls_types::{
        Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, Location, Position, Range,
        Uri,
    },
};

// Returns the current text of a project file: the open document if the editor has it open,
// otherwise the contents of the file on disk.
pub fn text_for(state: &State, relative_path: &Path) -> Option<String> {
    let absolute_path = state.root.join(relative_path);
    if let Some(uri) = path_to_uri(&absolute_path)
        && let Some(entry) = state.documents.get(&uri)
    {
        return Some(entry.clone());
    }
    std::fs::read_to_string(&absolute_path).ok()
}

// Computes the LSP location of a directive's label.
pub fn location_of(state: &State, spanned: &SpannedDirective) -> Option<Location> {
    let directive = &spanned.directive;
    let uri = path_to_uri(&state.root.join(&directive.path))?;
    let text = text_for(state, &directive.path)?;
    let range = label_range(&text, spanned)?;
    Some(Location { uri, range })
}

// Rebuilds the project-wide index by walking the project root. Open documents are parsed from
// their in-memory contents; everything else is read from disk.
pub fn scan(state: &Arc<State>) -> Result<(), String> {
    let root = state.root.clone();
    // The `unwrap`s are safe assuming no poisoning.
    let ignore_rules = state.config.read().unwrap().ignore_rules.clone();
    let regexes = state.regexes.read().unwrap().clone();
    let documents = state.documents.clone();
    let index = Arc::new(Mutex::new(Index::default()));
    let index_clone = index.clone();
    let root_clone = root.clone();

    walk::walk(&root, &ignore_rules, move |file_path, file| {
        // The `unwrap` is safe because the walker is rooted at `root_clone`.
        let relative_path = file_path.strip_prefix(&root_clone).unwrap();
        let absolute_path = root_clone.join(relative_path);
        let spanned = if let Some(uri) = path_to_uri(&absolute_path)
            && let Some(entry) = documents.get(&uri)
        {
            crate::directive::parse_spanned(
                &regexes.tag,
                &regexes.group,
                &regexes.r#ref,
                &regexes.file,
                &regexes.dir,
                relative_path,
                entry.as_bytes(),
            )
        } else {
            crate::directive::parse_spanned(
                &regexes.tag,
                &regexes.group,
                &regexes.r#ref,
                &regexes.file,
                &regexes.dir,
                relative_path,
                BufReader::new(file),
            )
        };

        let mut index = index_clone.lock().unwrap(); // Safe assuming no poisoning
        for tag in spanned.tags {
            index
                .tags
                .entry(tag.directive.label.clone())
                .or_insert_with(Vec::new)
                .push(tag);
        }
        for group in spanned.groups {
            index
                .groups
                .entry(group.directive.label.clone())
                .or_insert_with(Vec::new)
                .push(group);
        }
        index.refs.extend(spanned.refs);
        index.files.extend(spanned.files);
        index.dirs.extend(spanned.dirs);
        index.project_files.insert(relative_path.to_owned());
        for ancestor in relative_path.ancestors().skip(1) {
            if !ancestor.as_os_str().is_empty() {
                index.project_dirs.insert(ancestor.to_owned());
            }
        }
    })?;

    *state.index.write().unwrap() = std::mem::take(&mut *index.lock().unwrap());
    Ok(())
}

// A short diagnostic message for a check error, suitable for display in an editor.
fn short_message(error: &CheckError<SpannedDirective>) -> String {
    let directive = &error.directives[0];
    let label = &directive.directive.label;
    match error.kind {
        ErrorKind::DuplicateTag => format!("Duplicate tag `{label}`"),
        ErrorKind::SingletonGroup => format!("Group `{label}` has only one member"),
        ErrorKind::TargetCollision => {
            format!("Label `{label}` is used by both a tag and a group")
        }
        ErrorKind::DanglingReference => format!("No tag or group found for `{label}`"),
        // File and directory reference errors carry their detail in the full message.
        ErrorKind::FileReference | ErrorKind::DirReference => error.message.trim_end().to_owned(),
    }
}

// Computes the diagnostics for the whole project, keyed by document URI.
pub fn compute_diagnostics(state: &State, index: &Index) -> HashMap<Uri, Vec<Diagnostic>> {
    let mut errors = Vec::<CheckError<SpannedDirective>>::new();
    errors.extend(crate::duplicates::check(&index.tags));
    errors.extend(crate::groups::check(&index.groups));
    errors.extend(crate::target_collisions::check(&index.tags, &index.groups));
    let targets = index
        .tags
        .keys()
        .chain(index.groups.keys())
        .cloned()
        .collect::<HashSet<String>>();
    errors.extend(crate::references::check(&targets, &index.refs));
    let root = state.root.clone();
    errors.extend(crate::file_references::check(&root, &index.files));
    errors.extend(crate::dir_references::check(&root, &index.dirs));

    let mut result = HashMap::<Uri, Vec<Diagnostic>>::new();
    for error in &errors {
        let message = short_message(error);
        for (i, spanned) in error.directives.iter().enumerate() {
            let Some(Location { uri, range }) = location_of(state, spanned) else {
                continue;
            };
            let related = error
                .directives
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .filter_map(|(_, other)| location_of(state, other))
                .map(|location| DiagnosticRelatedInformation {
                    location,
                    message: "related directive".to_owned(),
                })
                .collect::<Vec<_>>();
            result.entry(uri).or_default().push(Diagnostic {
                range,
                severity: Some(DiagnosticSeverity::ERROR),
                source: Some("tagref".to_owned()),
                message: message.clone(),
                related_information: if related.is_empty() {
                    None
                } else {
                    Some(related)
                },
                ..Default::default()
            });
        }
    }

    // Tags and groups with no references get a warning, mirroring `list-unused`.
    for (map, kind) in [(&index.tags, "Tag"), (&index.groups, "Group")] {
        for (label, directives) in map {
            if index.refs.iter().any(|r| r.directive.label == *label) {
                continue;
            }
            for directive in directives {
                let Some(Location { uri, range }) = location_of(state, directive) else {
                    continue;
                };
                result.entry(uri).or_default().push(Diagnostic {
                    range,
                    severity: Some(DiagnosticSeverity::WARNING),
                    source: Some("tagref".to_owned()),
                    message: format!("{kind} `{label}` is not referenced"),
                    ..Default::default()
                });
            }
        }
    }
    result
}

// Rescans the project and publishes the resulting diagnostics, clearing stale ones.
pub async fn refresh(state: &Arc<State>, client: &Client) {
    if let Err(error) = scan(state) {
        client
            .log_message(
                tower_lsp_server::ls_types::MessageType::WARNING,
                format!("tagref rescan failed: {error}"),
            )
            .await;
        return;
    }

    let diagnostics = {
        let index = state.index.read().unwrap(); // Safe assuming no poisoning
        compute_diagnostics(state, &index)
    };

    let stale_uris = {
        let diagnosed = state.diagnosed.read().unwrap(); // Safe assuming no poisoning
        diagnosed
            .iter()
            .filter(|uri| !diagnostics.contains_key(*uri))
            .cloned()
            .collect::<Vec<_>>()
    };
    for uri in stale_uris {
        client.publish_diagnostics(uri, Vec::new(), None).await;
    }
    for (uri, diags) in &diagnostics {
        client
            .publish_diagnostics(uri.clone(), diags.clone(), None)
            .await;
    }
    *state.diagnosed.write().unwrap() = diagnostics.keys().cloned().collect();
}

// Collects the LSP locations of the labels of the given directives.
pub fn locations_of<'a>(
    state: &State,
    directives: impl Iterator<Item = &'a SpannedDirective>,
) -> Vec<Location> {
    directives.filter_map(|d| location_of(state, d)).collect()
}

// Finds the directive whose label contains the given position, along with its LSP range.
pub fn directive_at(
    state: &State,
    uri: &Uri,
    position: Position,
) -> Option<(SpannedDirective, Range)> {
    let path = uri_to_path(uri)?;
    let relative_path = path.strip_prefix(&state.root).ok()?;
    let text = text_for(state, relative_path)?;

    let index = state.index.read().unwrap(); // Safe assuming no poisoning
    let all = index
        .tags
        .values()
        .flatten()
        .chain(index.groups.values().flatten())
        .chain(&index.refs)
        .chain(&index.files)
        .chain(&index.dirs);
    for spanned in all {
        if spanned.directive.path == relative_path
            && let Some(range) = label_range(&text, spanned)
            && crate::lsp::text::range_contains(&range, position)
        {
            return Some((spanned.clone(), range));
        }
    }
    None
}

// Returns the label of the directive at the given position, if any.
pub fn label_at(state: &State, uri: &Uri, position: Position) -> Option<(Type, String, Range)> {
    let (spanned, range) = directive_at(state, uri, position)?;
    Some((
        spanned.directive.r#type,
        spanned.directive.label.clone(),
        range,
    ))
}
