use crate::{
    directive::{SpannedDirective, Type, parse_spanned},
    lsp::{
        scan,
        state::State,
        text::{character_of, label_range, line_at, path_to_uri, uri_to_path},
    },
    path_util::resolve_target_path,
};
use regex::{Regex, escape};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, RwLock, atomic::Ordering},
    time::Duration,
};
use tower_lsp_server::{
    Client, LanguageServer,
    jsonrpc::{Error, Result},
    ls_types::{
        CodeLens, CodeLensOptions, CodeLensParams, Command, CompletionItem, CompletionItemKind,
        CompletionOptions, CompletionParams, CompletionResponse, DidChangeTextDocumentParams,
        DidChangeWatchedFilesParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
        DidSaveTextDocumentParams, DocumentSymbolParams, DocumentSymbolResponse, Documentation,
        FileEvent, GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverContents, HoverParams,
        HoverProviderCapability, InitializeParams, InitializeResult, InitializedParams, InlayHint,
        InlayHintLabel, InlayHintParams, Location, MarkupContent, MarkupKind, MessageType, OneOf,
        Position, PrepareRenameResponse, Range, ReferenceParams, Registration, RenameOptions,
        RenameParams, ServerCapabilities, ServerInfo, SymbolInformation, SymbolKind,
        TextDocumentPositionParams, TextDocumentSyncCapability, TextDocumentSyncKind, TextEdit,
        Uri, WorkDoneProgressOptions, WorkspaceEdit, WorkspaceSymbolParams,
        WorkspaceSymbolResponse,
    },
};

// How long to wait after a change before rescanning, so rapid edits coalesce into one rescan.
const RESCAN_DELAY: Duration = Duration::from_millis(200);

// The LSP server backend. The project state is only available after `initialize`, since the
// workspace root comes from the client.
pub struct Backend {
    client: Client,
    state: RwLock<Option<Arc<State>>>,
}

impl Backend {
    // Creates the backend. Called by `LspService::new` before `initialize`.
    pub fn new(client: Client) -> Self {
        Self {
            client,
            state: RwLock::new(None),
        }
    }

    // Returns the shared state, if `initialize` has run.
    fn state(&self) -> Option<Arc<State>> {
        self.state.read().unwrap().clone() // Safe assuming no poisoning
    }

    // Schedules a debounced rescan and diagnostics republish.
    fn schedule_refresh(&self) {
        let Some(state) = self.state() else {
            return;
        };
        let version = state.version.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let client = self.client.clone();
        tokio::spawn(async move {
            tokio::time::sleep(RESCAN_DELAY).await;
            // Skip the rescan if a newer change arrived while we were sleeping.
            if state.version.load(Ordering::SeqCst) != version {
                return;
            }
            scan::refresh(&state, &client).await;
        });
    }
}

// Converts a UTF-16 character offset within a line to a byte offset.
fn byte_offset_of(line: &str, character: u32) -> usize {
    let mut units = 0_u32;
    for (index, ch) in line.char_indices() {
        if units >= character {
            return index;
        }
        units += u32::try_from(ch.len_utf16()).unwrap_or(u32::MAX);
    }
    line.len()
}

// Lexically normalizes a relative path, resolving `.` and `..` components without touching the
// filesystem.
fn normalize_relative(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

#[allow(clippy::unused_async_trait_impl)]
impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        let root = params
            .workspace_folders
            .and_then(|folders| folders.into_iter().next())
            .and_then(|folder| uri_to_path(&folder.uri))
            .or_else(|| {
                #[allow(deprecated)]
                params.root_uri.as_ref().and_then(uri_to_path)
            })
            .or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| Error::invalid_params("tagref: no workspace root"))?;

        let state = State::new(root).map_err(Error::invalid_params)?;
        *self.state.write().unwrap() = Some(state); // Safe assuming no poisoning

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                definition_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec!["[".to_owned(), ":".to_owned()]),
                    ..Default::default()
                }),
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: WorkDoneProgressOptions::default(),
                })),
                document_symbol_provider: Some(OneOf::Left(true)),
                workspace_symbol_provider: Some(OneOf::Left(true)),
                code_lens_provider: Some(CodeLensOptions {
                    resolve_provider: Some(false),
                }),
                inlay_hint_provider: Some(OneOf::Left(true)),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "tagref".to_owned(),
                version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            }),
            ..Default::default()
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        // Ask the client to watch the whole workspace, so changes to files that aren't open in
        // the editor (including `tagref.yml`) are reported via `workspace/didChangeWatchedFiles`.
        // This is spawned because it waits for the client to respond, and we don't want to block
        // `initialized` on that.
        let client = self.client.clone();
        tokio::spawn(async move {
            let registration = Registration {
                id: "tagref-watched-files".to_owned(),
                method: "workspace/didChangeWatchedFiles".to_owned(),
                register_options: Some(serde_json::json!({
                    "watchers": [{ "globPattern": "**/*" }],
                })),
            };
            if let Err(error) = client.register_capability(vec![registration]).await {
                client
                    .log_message(
                        MessageType::WARNING,
                        format!("tagref: could not register file watchers: {error}"),
                    )
                    .await;
            }
        });

        // Do the initial scan and publish diagnostics.
        if let Some(state) = self.state() {
            scan::refresh(&state, &self.client).await;
        }
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        if let Some(state) = self.state() {
            state
                .documents
                .insert(params.text_document.uri, params.text_document.text);
        }
        self.schedule_refresh();
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        // We use full-document sync, so the last change event has the entire text.
        if let Some(state) = self.state()
            && let Some(change) = params.content_changes.into_iter().last()
        {
            state
                .documents
                .insert(params.text_document.uri, change.text);
        }
        self.schedule_refresh();
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        if let (Some(state), Some(text)) = (self.state(), params.text) {
            state.documents.insert(params.text_document.uri, text);
        }
        self.schedule_refresh();
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        if let Some(state) = self.state() {
            state.documents.remove(&params.text_document.uri);
        }
        self.schedule_refresh();
    }

    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        let Some(state) = self.state() else {
            return;
        };

        // `tagref.yml` is the authority for the sigil literals and ignore rules, so reload the
        // configuration (and recompile the sigil regexes) when it changes.
        let config_path = state.root.join("tagref.yml");
        let config_changed = params
            .changes
            .iter()
            .any(|FileEvent { uri, .. }| uri_to_path(uri).is_some_and(|path| path == config_path));
        if config_changed {
            match state.reload_config() {
                Ok(()) => {
                    self.client
                        .log_message(MessageType::INFO, "tagref: reloaded tagref.yml")
                        .await;
                }
                Err(error) => {
                    self.client
                        .show_message(
                            MessageType::ERROR,
                            format!(
                                "tagref: invalid tagref.yml, keeping the previous \
                                 configuration: {error}"
                            ),
                        )
                        .await;
                }
            }
        }

        self.schedule_refresh();
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let position = params.text_document_position_params;
        let Some((spanned, _)) =
            scan::directive_at(&state, &position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let directive = &spanned.directive;

        match directive.r#type {
            // A reference jumps to the tag or group it points to.
            Type::Ref => {
                let index = state.index.read().unwrap(); // Safe assuming no poisoning
                let mut locations = Vec::new();
                for map in [&index.tags, &index.groups] {
                    if let Some(targets) = map.get(&directive.label) {
                        locations.extend(scan::locations_of(&state, targets.iter()));
                    }
                }
                Ok(Some(GotoDefinitionResponse::Array(locations)))
            }
            // A file or directory reference jumps to the path itself.
            Type::File | Type::Dir => {
                // The `unwrap` is safe because `path` should always exist in some parent directory.
                let parent = directive.path.parent().unwrap_or(Path::new(""));
                let target = resolve_target_path(&state.root, parent, Path::new(&directive.label));
                let Some(uri) = path_to_uri(&target) else {
                    return Ok(None);
                };
                Ok(Some(GotoDefinitionResponse::Array(vec![Location {
                    uri,
                    range: Range::default(),
                }])))
            }
            Type::Tag | Type::Group => Ok(None),
        }
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let position = params.text_document_position;
        let Some((r#type, label, _)) =
            scan::label_at(&state, &position.text_document.uri, position.position)
        else {
            return Ok(None);
        };

        let index = state.index.read().unwrap(); // Safe assuming no poisoning
        let mut locations = Vec::new();
        match r#type {
            // References to a tag or group label are all the `ref` directives with that
            // label, plus the declarations themselves if requested.
            Type::Ref | Type::Tag | Type::Group => {
                locations.extend(scan::locations_of(
                    &state,
                    index.refs.iter().filter(|r| r.directive.label == label),
                ));
                if params.context.include_declaration {
                    for map in [&index.tags, &index.groups] {
                        if let Some(declarations) = map.get(&label) {
                            locations.extend(scan::locations_of(&state, declarations.iter()));
                        }
                    }
                }
            }
            Type::File => {
                locations.extend(scan::locations_of(
                    &state,
                    index.files.iter().filter(|f| f.directive.label == label),
                ));
            }
            Type::Dir => {
                locations.extend(scan::locations_of(
                    &state,
                    index.dirs.iter().filter(|d| d.directive.label == label),
                ));
            }
        }
        Ok(Some(locations))
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let position = params.text_document_position;
        let Some(path) = uri_to_path(&position.text_document.uri) else {
            return Ok(None);
        };
        let Some(relative_path) = path.strip_prefix(&state.root).ok() else {
            return Ok(None);
        };
        let Some(text) = scan::text_for(&state, relative_path) else {
            return Ok(None);
        };
        let Some(line) = line_at(&text, position.position) else {
            return Ok(None);
        };
        let cursor = byte_offset_of(line, position.position.character).min(line.len());
        let prefix = &line[..cursor];

        // Determine which directive (if any) the cursor is inside, based on the sigils.
        let config = state.config.read().unwrap(); // Safe assuming no poisoning
        let sigils = [
            (&config.tag_sigil, Type::Tag),
            (&config.group_sigil, Type::Group),
            (&config.ref_sigil, Type::Ref),
            (&config.file_sigil, Type::File),
            (&config.dir_sigil, Type::Dir),
        ];
        for (sigil, r#type) in sigils {
            let Ok(regex) = Regex::new(&format!("(?i)\\[\\s*{}\\s*:([^\\]]*)$", escape(sigil)))
            else {
                continue;
            };
            let Some(captures) = regex.captures(prefix) else {
                continue;
            };
            // The `unwrap` is safe because the label capture group always participates.
            let partial = captures.get(1).unwrap();
            let partial_text = partial.as_str();
            let label_start = partial.range().start;
            let range = Range {
                start: Position {
                    line: position.position.line,
                    character: character_of(&line[..label_start], label_start),
                },
                end: position.position,
            };
            let items = completion_items(&state, r#type, partial_text, relative_path);
            return Ok(Some(CompletionResponse::Array(
                items
                    .into_iter()
                    .map(|mut item| {
                        let new_text = item.label.clone();
                        item.text_edit =
                            Some(tower_lsp_server::ls_types::CompletionTextEdit::Edit(
                                TextEdit { range, new_text },
                            ));
                        item
                    })
                    .collect(),
            )));
        }
        Ok(None)
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let Some((spanned, range)) =
            scan::directive_at(&state, &params.text_document.uri, params.position)
        else {
            return Ok(None);
        };
        if matches!(
            spanned.directive.r#type,
            Type::Tag | Type::Group | Type::Ref
        ) {
            Ok(Some(PrepareRenameResponse::Range(range)))
        } else {
            Ok(None)
        }
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let new_name = params.new_name.trim();
        if new_name.is_empty() || new_name.contains(']') {
            return Err(Error::invalid_params(
                "tagref: labels cannot be empty or contain `]`",
            ));
        }
        let position = params.text_document_position;
        let Some((spanned, _)) =
            scan::directive_at(&state, &position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let directive = &spanned.directive;
        if !matches!(directive.r#type, Type::Tag | Type::Group | Type::Ref) {
            return Ok(None);
        }
        let label = directive.label.clone();

        let index = state.index.read().unwrap(); // Safe assuming no poisoning
        let mut all = Vec::new();
        for map in [&index.tags, &index.groups] {
            if let Some(directives) = map.get(&label) {
                all.extend(directives.iter());
            }
        }
        all.extend(index.refs.iter().filter(|r| r.directive.label == label));
        let all = all.into_iter().cloned().collect::<Vec<_>>();
        drop(index);

        let mut changes = HashMap::<Uri, Vec<TextEdit>>::new();
        for spanned in all {
            if let Some(Location { uri, range }) = scan::location_of(&state, &spanned) {
                changes.entry(uri).or_default().push(TextEdit {
                    range,
                    new_text: new_name.to_owned(),
                });
            }
        }
        Ok(Some(WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        }))
    }

    #[allow(deprecated)]
    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let uri = params.text_document.uri;
        let Some(path) = uri_to_path(&uri) else {
            return Ok(None);
        };
        let Some(relative_path) = path.strip_prefix(&state.root).ok() else {
            return Ok(None);
        };
        let Some(text) = scan::text_for(&state, relative_path) else {
            return Ok(None);
        };
        let regexes = state.regexes.read().unwrap().clone(); // Safe assuming no poisoning
        let spanned = parse_spanned(
            &regexes.tag,
            &regexes.group,
            &regexes.r#ref,
            &regexes.file,
            &regexes.dir,
            relative_path,
            text.as_bytes(),
        );

        let mut symbols = Vec::new();
        for directive in spanned.tags.iter().chain(&spanned.groups) {
            let Some(range) = label_range(&text, directive) else {
                continue;
            };
            symbols.push(SymbolInformation {
                name: directive.directive.label.clone(),
                kind: if directive.directive.r#type == Type::Tag {
                    SymbolKind::CONSTANT
                } else {
                    SymbolKind::MODULE
                },
                tags: None,
                deprecated: None,
                location: Location {
                    uri: uri.clone(),
                    range,
                },
                container_name: None,
            });
        }
        Ok(Some(DocumentSymbolResponse::Flat(symbols)))
    }

    #[allow(deprecated)]
    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<WorkspaceSymbolResponse>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let query = params.query.to_lowercase();
        let index = state.index.read().unwrap(); // Safe assuming no poisoning
        let mut symbols = Vec::new();
        for (map, kind) in [
            (&index.tags, SymbolKind::CONSTANT),
            (&index.groups, SymbolKind::MODULE),
        ] {
            for (label, directives) in map {
                if !query.is_empty() && !label.to_lowercase().contains(&query) {
                    continue;
                }
                for directive in directives {
                    if let Some(location) = scan::location_of(&state, directive) {
                        symbols.push(SymbolInformation {
                            name: label.clone(),
                            kind,
                            tags: None,
                            deprecated: None,
                            location,
                            container_name: None,
                        });
                    }
                }
            }
        }
        Ok(Some(WorkspaceSymbolResponse::Flat(symbols)))
    }

    async fn code_lens(&self, params: CodeLensParams) -> Result<Option<Vec<CodeLens>>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let uri = params.text_document.uri;
        let Some(path) = uri_to_path(&uri) else {
            return Ok(None);
        };
        let Some(relative_path) = path.strip_prefix(&state.root).ok() else {
            return Ok(None);
        };
        let Some(text) = scan::text_for(&state, relative_path) else {
            return Ok(None);
        };
        let regexes = state.regexes.read().unwrap().clone(); // Safe assuming no poisoning
        let spanned = parse_spanned(
            &regexes.tag,
            &regexes.group,
            &regexes.r#ref,
            &regexes.file,
            &regexes.dir,
            relative_path,
            text.as_bytes(),
        );

        let mut lenses = Vec::new();
        for directive in spanned.tags.iter().chain(&spanned.groups) {
            let Some(range) = label_range(&text, directive) else {
                continue;
            };
            let label = &directive.directive.label;
            let index = state.index.read().unwrap(); // Safe assuming no poisoning
            let references = index
                .refs
                .iter()
                .filter(|r| r.directive.label == *label)
                .filter_map(|r| scan::location_of(&state, r))
                .collect::<Vec<_>>();
            let count = references.len();
            drop(index);
            lenses.push(CodeLens {
                range,
                command: Some(Command {
                    title: format!("{count} reference{}", if count == 1 { "" } else { "s" }),
                    command: "editor.action.showReferences".to_owned(),
                    arguments: Some(vec![
                        serde_json::to_value(&uri).unwrap_or_default(),
                        serde_json::to_value(range.start).unwrap_or_default(),
                        serde_json::to_value(&references).unwrap_or_default(),
                    ]),
                }),
                data: None,
            });
        }
        Ok(Some(lenses))
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let position = params.text_document_position_params;
        let Some((spanned, range)) =
            scan::directive_at(&state, &position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        // Hovering over a tag or group lists the references pointing to it, as a markdown list of
        // `<file>:<line>` locations (the same format used in completion documentation).
        if !matches!(spanned.directive.r#type, Type::Tag | Type::Group) {
            return Ok(None);
        }
        let label = &spanned.directive.label;
        let index = state.index.read().unwrap(); // Safe assuming no poisoning
        let references = index
            .refs
            .iter()
            .filter(|r| r.directive.label == *label)
            .collect::<Vec<_>>();
        let locations = location_strings(&state, references.into_iter());
        drop(index);

        let value = if locations.is_empty() {
            "No references.".to_owned()
        } else {
            locations
                .iter()
                .map(|location| format!("- `{location}`"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }),
            range: Some(range),
        }))
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let Some(state) = self.state() else {
            return Ok(None);
        };
        let uri = params.text_document.uri;
        let Some(path) = uri_to_path(&uri) else {
            return Ok(None);
        };
        let Some(relative_path) = path.strip_prefix(&state.root).ok() else {
            return Ok(None);
        };
        let Some(text) = scan::text_for(&state, relative_path) else {
            return Ok(None);
        };
        let regexes = state.regexes.read().unwrap().clone(); // Safe assuming no poisoning
        let spanned = parse_spanned(
            &regexes.tag,
            &regexes.group,
            &regexes.r#ref,
            &regexes.file,
            &regexes.dir,
            relative_path,
            text.as_bytes(),
        );

        // Each reference gets a hint at the end of its label showing where the target is
        // defined, as `<file>:<line>` (or the resolved path for file/directory references).
        let index = state.index.read().unwrap(); // Safe assuming no poisoning
        let mut hints = Vec::new();
        let mut push_hint = |directive: &SpannedDirective, hint_text: Option<String>| {
            let Some(range) = label_range(&text, directive) else {
                return;
            };
            // Skip hints outside the requested visible range.
            if range.end.line < params.range.start.line || range.start.line > params.range.end.line
            {
                return;
            }
            if let Some(hint_text) = hint_text {
                hints.push(InlayHint {
                    position: range.end,
                    label: InlayHintLabel::String(hint_text),
                    kind: None,
                    text_edits: None,
                    tooltip: None,
                    // Left padding visually separates the hint from the reference label.
                    padding_left: Some(true),
                    padding_right: None,
                    data: None,
                });
            }
        };
        for r#ref in &spanned.refs {
            let mut locations = Vec::new();
            for map in [&index.tags, &index.groups] {
                if let Some(declarations) = map.get(&r#ref.directive.label) {
                    locations.extend(location_strings(&state, declarations.iter()));
                }
            }
            push_hint(r#ref, Some(locations.join(", ")));
        }
        for file in &spanned.files {
            // The `unwrap` is safe because the path should always have a parent.
            let parent = file.directive.path.parent().unwrap_or(Path::new(""));
            let target = resolve_target_path(&state.root, parent, Path::new(&file.directive.label));
            let hint = target.strip_prefix(&state.root).map_or_else(
                |_| target.display().to_string(),
                |rel| rel.display().to_string(),
            );
            push_hint(file, Some(hint));
        }
        for dir in &spanned.dirs {
            // The `unwrap` is safe because the path should always have a parent.
            let parent = dir.directive.path.parent().unwrap_or(Path::new(""));
            let target = resolve_target_path(&state.root, parent, Path::new(&dir.directive.label));
            let hint = target.strip_prefix(&state.root).map_or_else(
                |_| target.display().to_string(),
                |rel| rel.display().to_string(),
            );
            push_hint(dir, Some(hint));
        }
        Ok(Some(hints))
    }
}

// Builds the completion items for a directive of the given type. `partial` is the text of the
// label typed so far, and `relative_path` is the file being edited (used to resolve `./` and
// `../` path prefixes for file and directory references).
fn completion_items(
    state: &State,
    r#type: Type,
    partial: &str,
    relative_path: &Path,
) -> Vec<CompletionItem> {
    let index = state.index.read().unwrap(); // Safe assuming no poisoning
    match r#type {
        Type::Ref => label_items(
            state,
            &index.tags,
            CompletionItemKind::CONSTANT,
            "tag",
            partial,
        )
        .into_iter()
        .chain(label_items(
            state,
            &index.groups,
            CompletionItemKind::MODULE,
            "group",
            partial,
        ))
        .collect(),
        Type::Tag => label_items(
            state,
            &index.tags,
            CompletionItemKind::CONSTANT,
            "tag",
            partial,
        ),
        Type::Group => label_items(
            state,
            &index.groups,
            CompletionItemKind::MODULE,
            "group",
            partial,
        ),
        Type::File => path_items(
            &index.project_files,
            &index.project_dirs,
            partial,
            relative_path,
        )
        .into_iter()
        .map(|(label, is_dir)| CompletionItem {
            label,
            kind: Some(if is_dir {
                CompletionItemKind::FOLDER
            } else {
                CompletionItemKind::FILE
            }),
            ..Default::default()
        })
        .collect(),
        Type::Dir => path_items(&HashSet::new(), &index.project_dirs, partial, relative_path)
            .into_iter()
            .map(|(label, _)| CompletionItem {
                label,
                kind: Some(CompletionItemKind::FOLDER),
                ..Default::default()
            })
            .collect(),
    }
}

// Builds completion items for the labels in `map` that start with `partial`. The documentation
// shows where the label is defined: a single `<file>:<line>` for tags, or a markdown list of all
// locations for groups.
fn label_items(
    state: &State,
    map: &HashMap<String, Vec<SpannedDirective>>,
    kind: CompletionItemKind,
    detail: &'static str,
    partial: &str,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    for (label, directives) in map {
        if !label.starts_with(partial) {
            continue;
        }
        let locations = location_strings(state, directives.iter());
        let documentation = if locations.is_empty() {
            None
        } else if detail == "group" {
            let value = locations
                .iter()
                .map(|location| format!("- `{location}`"))
                .collect::<Vec<_>>()
                .join("\n");
            Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }))
        } else {
            Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: format!("`{}`", locations[0]),
            }))
        };
        items.push(CompletionItem {
            label: label.clone(),
            kind: Some(kind),
            detail: Some(detail.to_owned()),
            documentation,
            ..Default::default()
        });
    }
    items
}

// Formats the locations of the given directives as `<file>:<line>` strings relative to the project
// root, with 1-based line numbers.
fn location_strings<'a>(
    state: &State,
    directives: impl Iterator<Item = &'a SpannedDirective>,
) -> Vec<String> {
    directives
        .filter_map(|directive| {
            let location = scan::location_of(state, directive)?;
            let path = uri_to_path(&location.uri)?;
            let relative = path.strip_prefix(&state.root).ok()?;
            Some(format!(
                "{}:{}",
                relative.display(),
                location.range.start.line + 1
            ))
        })
        .collect()
}

// Computes path completion candidates for a partial path. Each candidate is the next path
// segment to insert, with a trailing `/` for directories.
fn path_items(
    files: &HashSet<PathBuf>,
    dirs: &HashSet<PathBuf>,
    partial: &str,
    relative_path: &Path,
) -> Vec<(String, bool)> {
    // Paths starting with `.` or `..` are relative to the directory of the current file.
    let joined_owned;
    let (base_dir, rest): (String, &str) =
        if partial.starts_with("./") || partial.starts_with("../") {
            let current_dir = relative_path.parent().unwrap_or(Path::new(""));
            joined_owned = normalize_relative(&current_dir.join(partial))
                .to_string_lossy()
                .into_owned();
            match joined_owned.rfind('/') {
                Some(index) => (joined_owned[..index].to_owned(), &joined_owned[index + 1..]),
                None => (String::new(), joined_owned.as_str()),
            }
        } else {
            match partial.rfind('/') {
                Some(index) => (partial[..index].to_owned(), &partial[index + 1..]),
                None => (String::new(), partial),
            }
        };
    let base = Path::new(&base_dir);

    let mut candidates = HashSet::new();
    let mut consider = |entry: &PathBuf, is_dir: bool| {
        if let Ok(relative) = entry.strip_prefix(base)
            && let Some(first) = relative.components().next()
        {
            let segment = first.as_os_str().to_string_lossy();
            if segment.starts_with(rest) {
                let mut label = segment.into_owned();
                if is_dir || relative.components().count() > 1 {
                    label.push('/');
                }
                candidates.insert((label, is_dir || relative.components().count() > 1));
            }
        }
    };
    for file in files {
        consider(file, false);
    }
    for dir in dirs {
        consider(dir, true);
    }

    let mut result = candidates.into_iter().collect::<Vec<_>>();
    result.sort();
    result
}
