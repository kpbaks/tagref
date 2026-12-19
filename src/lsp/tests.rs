use crate::lsp::backend::Backend;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::mpsc;
use tower::{Service, ServiceExt};
use tower_lsp_server::{LspService, jsonrpc::Request, ls_types::Uri};

// Builds fixture text while keeping Tagref's own scanner from seeing real directives in this
// file: write `?` before a sigil (e.g. `[?tag:foo]`) and it is stripped here.
fn fixture(text: &str) -> String {
    text.replace('?', "")
}

// Creates a unique temporary project directory with the given files (path -> contents).
fn temp_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("tagref-lsp-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    for (relative_path, contents) in files {
        let path = root.join(relative_path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    root
}

// Sends a request to the service and returns the JSON result.
async fn call(
    service: &mut LspService<Backend>,
    id: i64,
    method: &'static str,
    params: Value,
) -> Value {
    let response = service
        .ready()
        .await
        .unwrap()
        .call(Request::build(method).params(params).id(id).finish())
        .await
        .unwrap();
    response
        .expect("expected a response")
        .result()
        .cloned()
        .unwrap_or(Value::Null)
}

// Sends a notification to the service.
async fn notify(service: &mut LspService<Backend>, method: &'static str, params: Value) {
    let response = service
        .ready()
        .await
        .unwrap()
        .call(Request::build(method).params(params).finish())
        .await
        .unwrap();
    assert!(response.is_none());
}

// Starts a server over a temporary project and completes the initialize handshake. Server-to-
// client messages (including the `client/registerCapability` request the server spawns, which we
// leave unanswered) are drained into a channel by a background task, so publishing never blocks.
async fn start(root: &Path) -> (LspService<Backend>, mpsc::UnboundedReceiver<Request>) {
    let (mut service, socket) = LspService::new(Backend::new);
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut socket = socket;
        while let Some(message) = socket.next().await {
            let _ = tx.send(message);
        }
    });
    let uri = Uri::from_file_path(root).unwrap();
    let result = call(
        &mut service,
        1,
        "initialize",
        json!({
            "capabilities": {},
            "workspaceFolders": [{ "uri": uri.as_str(), "name": "test" }],
            "rootUri": uri.as_str(),
        }),
    )
    .await;
    assert_eq!(result["capabilities"]["definitionProvider"], true);
    assert!(result["capabilities"]["codeLensProvider"].is_object());

    notify(&mut service, "initialized", json!({})).await;

    (service, rx)
}

// Reads server-to-client messages until one with the given method arrives.
async fn next_server_message(
    rx: &mut mpsc::UnboundedReceiver<Request>,
    method: &'static str,
) -> Request {
    let mut attempts = 0_u32;
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("timed out waiting for a server message")
            .expect("server message channel closed");
        if message.method() == method {
            return message;
        }
        attempts += 1;
        assert!(attempts < 100, "too many messages without `{method}`");
    }
}

// The position just after `needle` within `line_text`, as an LSP position on line `line`.
fn position_of(line_text: &str, needle: &str, line: u32) -> Value {
    let byte = line_text.find(needle).unwrap() + needle.len();
    let character = line_text[..byte].encode_utf16().count();
    json!({ "line": line, "character": character })
}

#[tokio::test]
async fn diagnostics_for_dangling_reference() {
    let root = temp_project(
        "diagnostics",
        &[(
            "main.rs",
            &fixture(
                "// [?tag:alpha]\n// [?tag:unused]\nfn main() {} // [?ref:alpha] [?ref:missing]\n",
            ),
        )],
    );
    let (_service, mut rx) = start(&root).await;

    let message = next_server_message(&mut rx, "textDocument/publishDiagnostics").await;
    let params = message.params().cloned().unwrap();
    let uri = Uri::from_file_path(root.join("main.rs")).unwrap();
    assert_eq!(params["uri"], json!(uri.as_str()));
    let diagnostics = params["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 2);
    for diagnostic in diagnostics {
        assert_eq!(diagnostic["source"], json!("tagref"));
    }
    let dangling = diagnostics
        .iter()
        .find(|d| d["severity"] == json!(1_i32))
        .unwrap();
    assert!(
        dangling["message"]
            .as_str()
            .unwrap()
            .contains("No tag or group found for `missing`")
    );
    // The diagnostic is placed on the label of `ref:missing`.
    assert_eq!(dangling["range"]["start"]["line"], json!(2_i32));
    // The unreferenced tag gets a warning on its own line.
    let unused = diagnostics
        .iter()
        .find(|d| d["severity"] == json!(2_i32))
        .unwrap();
    assert!(
        unused["message"]
            .as_str()
            .unwrap()
            .contains("Tag `unused` is not referenced")
    );
    assert_eq!(unused["range"]["start"]["line"], json!(1_i32));

    fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn definition_references_and_rename() {
    let main_rs = fixture("// [?tag:alpha]\nfn main() {} // [?ref:alpha]\n");
    let root = temp_project(
        "navigation",
        &[
            ("main.rs", &main_rs),
            ("other.rs", &fixture("// [?ref:alpha]\n")),
        ],
    );
    let (mut service, mut rx) = start(&root).await;
    let _ = &mut rx; // No diagnostics are expected in this project.

    let main_uri = Uri::from_file_path(root.join("main.rs")).unwrap();
    let position = position_of(main_rs.lines().nth(1).unwrap(), "[ref:alpha", 1);

    // Go to definition on `ref:alpha` jumps to `tag:alpha` on line 0.
    let result = call(
        &mut service,
        2,
        "textDocument/definition",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": position,
        }),
    )
    .await;
    let locations = result.as_array().unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0]["uri"], json!(main_uri.as_str()));
    assert_eq!(locations[0]["range"]["start"]["line"], json!(0_i32));

    // References with includeDeclaration finds the ref in main.rs, the ref in other.rs, and
    // the tag declaration.
    let result = call(
        &mut service,
        3,
        "textDocument/references",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": position,
            "context": { "includeDeclaration": true },
        }),
    )
    .await;
    let locations = result.as_array().unwrap();
    assert_eq!(locations.len(), 3);

    // prepareRename accepts a position on the label.
    let result = call(
        &mut service,
        4,
        "textDocument/prepareRename",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": position,
        }),
    )
    .await;
    assert!(result.is_object());

    // Renaming `alpha` to `beta` edits the tag and both refs across both files.
    let result = call(
        &mut service,
        5,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": position,
            "newName": "beta",
        }),
    )
    .await;
    let changes = result["changes"].as_object().unwrap();
    assert_eq!(changes.len(), 2);
    let main_edits = changes[main_uri.as_str()].as_array().unwrap();
    assert_eq!(main_edits.len(), 2);
    assert!(
        main_edits
            .iter()
            .all(|edit| edit["newText"] == json!("beta"))
    );
    let other_uri = Uri::from_file_path(root.join("other.rs")).unwrap();
    assert_eq!(changes[other_uri.as_str()].as_array().unwrap().len(), 1);

    fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn completion_offers_labels_and_paths() {
    let main_rs =
        fixture("// [?tag:alpha]\n// [?ref:al]\n// [?file:ma]\n// [?ref:sy]\n// [?group:sync]\n");
    let other_rs = fixture("// [?group:sync]\n");
    let root = temp_project(
        "completion",
        &[("main.rs", &main_rs), ("other.rs", &other_rs)],
    );
    let (mut service, mut rx) = start(&root).await;
    let _ = &mut rx;

    let main_uri = Uri::from_file_path(root.join("main.rs")).unwrap();

    // Inside `[ref:al`, the completion offers the `alpha` tag, documented with where it is
    // defined as `<file>:<line>`.
    let result = call(
        &mut service,
        2,
        "textDocument/completion",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": position_of(main_rs.lines().nth(1).unwrap(), "[ref:al", 1),
        }),
    )
    .await;
    let items = result.as_array().unwrap();
    let labels = items
        .iter()
        .map(|item| item["label"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"alpha".to_owned()));
    let alpha = items
        .iter()
        .find(|item| item["label"] == json!("alpha"))
        .unwrap();
    assert_eq!(alpha["detail"], json!("tag"));
    assert_eq!(alpha["documentation"]["kind"], json!("markdown"));
    assert!(
        alpha["documentation"]["value"]
            .as_str()
            .unwrap()
            .contains("main.rs:1")
    );

    // The `sync` group item documents all of its locations as a markdown list.
    let result = call(
        &mut service,
        4,
        "textDocument/completion",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": position_of(main_rs.lines().nth(3).unwrap(), "[ref:sy", 3),
        }),
    )
    .await;
    let sync = result
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == json!("sync"))
        .unwrap();
    assert_eq!(sync["detail"], json!("group"));
    let doc = sync["documentation"]["value"].as_str().unwrap();
    assert!(doc.contains("- `main.rs:5`"));
    assert!(doc.contains("- `other.rs:1`"));

    // Inside `[file:ma`, the completion offers `main.rs`.
    let result = call(
        &mut service,
        3,
        "textDocument/completion",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": position_of(main_rs.lines().nth(2).unwrap(), "[file:ma", 2),
        }),
    )
    .await;
    let labels = result
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["label"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"main.rs".to_owned()));

    fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn symbols_and_code_lens() {
    let main_rs = fixture("// [?tag:alpha]\n// [?ref:alpha]\n");
    let root = temp_project("symbols", &[("main.rs", &main_rs)]);
    let (mut service, mut rx) = start(&root).await;
    let _ = &mut rx; // No diagnostics are expected in this project.

    let main_uri = Uri::from_file_path(root.join("main.rs")).unwrap();

    let result = call(
        &mut service,
        2,
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": main_uri.as_str() } }),
    )
    .await;
    let symbols = result.as_array().unwrap();
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0]["name"], json!("alpha"));

    let result = call(
        &mut service,
        3,
        "workspace/symbol",
        json!({ "query": "alp" }),
    )
    .await;
    assert_eq!(result.as_array().unwrap().len(), 1);

    let result = call(
        &mut service,
        4,
        "textDocument/codeLens",
        json!({ "textDocument": { "uri": main_uri.as_str() } }),
    )
    .await;
    let lenses = result.as_array().unwrap();
    assert_eq!(lenses.len(), 1);
    assert_eq!(lenses[0]["command"]["title"], json!("1 reference"));

    fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn hover_on_tag_lists_references() {
    let main_rs = fixture("// [?tag:alpha]\nfn main() {} // [?ref:alpha]\n// [?tag:lonely]\n");
    let other_rs = fixture("// [?ref:alpha]\n");
    let root = temp_project("hover", &[("main.rs", &main_rs), ("other.rs", &other_rs)]);
    let (mut service, mut rx) = start(&root).await;
    let _ = &mut rx;

    let main_uri = Uri::from_file_path(root.join("main.rs")).unwrap();

    // Hovering over `[tag:alpha]` lists both references as markdown `<file>:<line>` bullets.
    let result = call(
        &mut service,
        2,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": { "line": 0_i32, "character": 10_i32 },
        }),
    )
    .await;
    assert_eq!(result["contents"]["kind"], json!("markdown"));
    let value = result["contents"]["value"].as_str().unwrap();
    assert!(value.contains("- `main.rs:2`"));
    assert!(value.contains("- `other.rs:1`"));

    // Hovering over the unreferenced `[tag:lonely]` says so.
    let result = call(
        &mut service,
        3,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": { "line": 2_i32, "character": 10_i32 },
        }),
    )
    .await;
    assert_eq!(result["contents"]["value"], json!("No references."));

    // Hovering over a reference (not a tag/group) returns nothing.
    let result = call(
        &mut service,
        4,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "position": { "line": 1_i32, "character": 20_i32 },
        }),
    )
    .await;
    assert!(result.is_null());

    fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn inlay_hints_show_definition_locations() {
    let main_rs = fixture("// [?tag:alpha]\nfn main() {} // [?ref:alpha]\n// [?file:other.rs]\n");
    let root = temp_project(
        "inlay",
        &[("main.rs", &main_rs), ("other.rs", "// hello\n")],
    );
    let (mut service, mut rx) = start(&root).await;
    let _ = &mut rx;

    let main_uri = Uri::from_file_path(root.join("main.rs")).unwrap();
    let result = call(
        &mut service,
        2,
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": main_uri.as_str() },
            "range": {
                "start": { "line": 0_i32, "character": 0_i32 },
                "end": { "line": 10_i32, "character": 0_i32 },
            },
        }),
    )
    .await;
    let hints = result.as_array().unwrap();
    assert_eq!(hints.len(), 2);

    // The `ref:alpha` hint points at the tag definition.
    let ref_hint = hints
        .iter()
        .find(|h| h["position"]["line"] == json!(1_i32))
        .unwrap();
    assert_eq!(ref_hint["label"], json!("main.rs:1"));
    // The hint has left padding to visually separate it from the reference label.
    assert_eq!(ref_hint["paddingLeft"], json!(true));

    // The `file:other.rs` hint shows the resolved path.
    let file_hint = hints
        .iter()
        .find(|h| h["position"]["line"] == json!(2_i32))
        .unwrap();
    assert_eq!(file_hint["label"], json!("other.rs"));

    fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn tagref_yml_change_reloads_sigils() {
    // With the default sigils, `anchor:thing` is not a tag, so `ref:thing` dangles.
    let root = temp_project(
        "reload",
        &[("cfg.rs", &fixture("// [anchor:thing]\n// [?ref:thing]\n"))],
    );
    let (mut service, mut rx) = start(&root).await;

    // The initial diagnostics flag the dangling reference.
    let message = next_server_message(&mut rx, "textDocument/publishDiagnostics").await;
    let params = message.params().cloned().unwrap();
    let cfg_uri = Uri::from_file_path(root.join("cfg.rs")).unwrap();
    assert_eq!(params["uri"], json!(cfg_uri.as_str()));
    assert_eq!(params["diagnostics"].as_array().unwrap().len(), 1);

    // Create a `tagref.yml` with a custom tag sigil and notify the server.
    fs::write(root.join("tagref.yml"), "tag_sigil: anchor\n").unwrap();
    let config_uri = Uri::from_file_path(root.join("tagref.yml")).unwrap();
    notify(
        &mut service,
        "workspace/didChangeWatchedFiles",
        json!({ "changes": [{ "uri": config_uri.as_str(), "type": 2_i32 }] }),
    )
    .await;

    // After the debounce, the dangling-reference diagnostic is cleared because `anchor:thing`
    // is now recognized as a tag.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let message = next_server_message(&mut rx, "textDocument/publishDiagnostics").await;
    let params = message.params().cloned().unwrap();
    assert_eq!(params["uri"], json!(cfg_uri.as_str()));
    assert!(params["diagnostics"].as_array().is_some_and(Vec::is_empty));

    fs::remove_dir_all(&root).unwrap();
}
