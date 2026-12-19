use crate::{
    config::Config,
    directive::{SpannedDirective, compile_directive_regex},
};
use dashmap::DashMap;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, RwLock, atomic::AtomicU64},
};
use tower_lsp_server::ls_types::Uri;

// The five compiled sigil regular expressions, in the same order as the directive types.
#[derive(Clone)]
pub struct Regexes {
    pub tag: Regex,
    pub group: Regex,
    pub r#ref: Regex,
    pub file: Regex,
    pub dir: Regex,
}

impl Regexes {
    // Compiles the regular expressions for the sigils in the given configuration.
    pub fn compile(config: &Config) -> Self {
        Self {
            tag: compile_directive_regex(&config.tag_sigil),
            group: compile_directive_regex(&config.group_sigil),
            r#ref: compile_directive_regex(&config.ref_sigil),
            file: compile_directive_regex(&config.file_sigil),
            dir: compile_directive_regex(&config.dir_sigil),
        }
    }
}

// The project-wide index of all directives, built by scanning the project. Tags and groups are
// keyed by label; references are kept as a flat list.
#[derive(Default)]
pub struct Index {
    pub tags: HashMap<String, Vec<SpannedDirective>>,
    pub groups: HashMap<String, Vec<SpannedDirective>>,
    pub refs: Vec<SpannedDirective>,
    pub files: Vec<SpannedDirective>,
    pub dirs: Vec<SpannedDirective>,
    // All project files and directories (relative to the root), used for path completion.
    pub project_files: HashSet<PathBuf>,
    pub project_dirs: HashSet<PathBuf>,
}

// All the mutable state shared by the LSP request handlers.
pub struct State {
    // The project root, taken from the client's workspace folders.
    pub root: PathBuf,
    // The configuration and the compiled sigil regexes. These are replaced together when
    // `tagref.yml` changes.
    pub config: RwLock<Config>,
    pub regexes: RwLock<Regexes>,
    // The contents of the documents currently open in the editor, which may differ from disk.
    pub documents: DashMap<Uri, String>,
    // The project-wide directive index.
    pub index: RwLock<Index>,
    // Bumped on every change; used to coalesce rapid changes into one rescan.
    pub version: AtomicU64,
    // The URIs we have published diagnostics for, so we can clear stale ones.
    pub diagnosed: RwLock<HashSet<Uri>>,
}

impl State {
    // Creates the state for the given project root.
    pub fn new(root: PathBuf) -> Result<Arc<Self>, String> {
        let config = crate::config::load_from_root(&root)?;
        let regexes = Regexes::compile(&config);
        Ok(Arc::new(Self {
            root,
            config: RwLock::new(config),
            regexes: RwLock::new(regexes),
            documents: DashMap::new(),
            index: RwLock::new(Index::default()),
            version: AtomicU64::new(0),
            diagnosed: RwLock::new(HashSet::new()),
        }))
    }

    // Reloads the configuration and sigil regexes from `tagref.yml` at the project root. Returns
    // an error if the file is invalid; the caller keeps the previous configuration in that case.
    pub fn reload_config(&self) -> Result<(), String> {
        let config = crate::config::load_from_root(&self.root)?;
        let regexes = Regexes::compile(&config);
        *self.config.write().unwrap() = config; // Safe assuming no poisoning
        *self.regexes.write().unwrap() = regexes;
        Ok(())
    }
}
