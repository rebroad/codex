use super::RemotePluginDirectoryItem;
use super::RemotePluginScope;
use super::RemotePluginServiceConfig;
use chrono::DateTime;
use chrono::Utc;
use codex_login::CodexAuth;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::de::IgnoredAny;
use serde::de::SeqAccess;
use serde::de::Visitor;
use std::fmt;
use std::io::BufReader;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::time::Duration;
use std::time::SystemTime;
use tracing::warn;

// `plugin/list` and other callers that assume all plugins are available locally will be
// deprecated soon. Remove this catalog cache when those callers migrate to on-demand fetching.
const REMOTE_PLUGIN_CATALOG_DISK_CACHE_SCHEMA_VERSION: u8 = 1;
const REMOTE_PLUGIN_CATALOG_DISK_CACHE_DIR: &str = "cache/remote_plugin_catalog";
const REMOTE_PLUGIN_CATALOG_DISK_CACHE_TTL: Duration = Duration::from_secs(60 * 60 * 3);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct RemotePluginCatalogCacheKey {
    chatgpt_base_url: String,
    account_id: Option<String>,
    chatgpt_user_id: Option<String>,
    is_workspace_account: bool,
    // Global catalogs predate scoped cache keys and must keep their existing filenames.
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<RemotePluginScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collection: Option<String>,
}

impl RemotePluginCatalogCacheKey {
    fn new(
        config: &RemotePluginServiceConfig,
        auth: &CodexAuth,
        scope: RemotePluginScope,
        collection: Option<&str>,
    ) -> Option<Self> {
        let cache_key = Self {
            chatgpt_base_url: config.chatgpt_base_url.clone(),
            account_id: auth.get_account_id(),
            chatgpt_user_id: auth.get_chatgpt_user_id(),
            is_workspace_account: auth.is_workspace_account(),
            scope: (scope != RemotePluginScope::Global).then_some(scope),
            collection: collection.map(str::to_owned),
        };
        // Preserve global catalog caching for existing header-auth clients, but never share
        // user or workspace catalogs when the auth mode cannot identify their owner.
        if !matches!(scope, RemotePluginScope::Global)
            && cache_key.account_id.is_none()
            && cache_key.chatgpt_user_id.is_none()
        {
            return None;
        }

        Some(cache_key)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemotePluginCatalogDiskCache {
    schema_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fetched_at: Option<DateTime<Utc>>,
    plugins: Vec<RemotePluginDirectoryItem>,
}

#[derive(Deserialize)]
struct RemoteDiscoverablePluginCatalogDiskCache {
    schema_version: u8,
    #[serde(deserialize_with = "deserialize_remote_discoverable_plugins")]
    plugins: Vec<super::RemoteDiscoverablePlugin>,
}

#[derive(Deserialize)]
struct RemoteDiscoverablePluginDirectoryItem {
    id: String,
    name: String,
    scope: RemotePluginScope,
    #[serde(default)]
    discoverability: Option<super::RemotePluginShareDiscoverability>,
    installation_policy: codex_app_server_protocol::PluginInstallPolicy,
    #[serde(rename = "status", default)]
    availability: codex_app_server_protocol::PluginAvailability,
    release: RemoteDiscoverablePluginRelease,
}

#[derive(Deserialize)]
struct RemoteDiscoverablePluginRelease {
    display_name: String,
    description: String,
    #[serde(default)]
    app_ids: Vec<String>,
    interface: RemoteDiscoverablePluginReleaseInterface,
    #[serde(default)]
    skills: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
struct RemoteDiscoverablePluginReleaseInterface {
    short_description: Option<String>,
}

fn deserialize_remote_discoverable_plugins<'de, D>(
    deserializer: D,
) -> Result<Vec<super::RemoteDiscoverablePlugin>, D::Error>
where
    D: Deserializer<'de>,
{
    struct RemoteDiscoverablePluginsVisitor;

    impl<'de> Visitor<'de> for RemoteDiscoverablePluginsVisitor {
        type Value = Vec<super::RemoteDiscoverablePlugin>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a sequence of remote plugin directory items")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut plugins = Vec::new();
            while let Some(plugin) = seq.next_element::<RemoteDiscoverablePluginDirectoryItem>()? {
                let marketplace_name = match plugin.scope {
                    RemotePluginScope::Global => super::REMOTE_GLOBAL_MARKETPLACE_NAME,
                    RemotePluginScope::User => super::REMOTE_CREATED_BY_ME_MARKETPLACE_NAME,
                    RemotePluginScope::Workspace => match plugin.discoverability {
                        Some(super::RemotePluginShareDiscoverability::Listed) => {
                            super::REMOTE_WORKSPACE_MARKETPLACE_NAME
                        }
                        Some(
                            super::RemotePluginShareDiscoverability::Private
                            | super::RemotePluginShareDiscoverability::Unlisted,
                        ) => super::REMOTE_WORKSPACE_SHARED_WITH_ME_MARKETPLACE_NAME,
                        None => {
                            tracing::warn!(
                                plugin_id = %plugin.id,
                                "ignoring cached remote plugin recommendation entry without discoverability"
                            );
                            continue;
                        }
                    },
                };
                let plugin_id =
                    match super::PluginId::new(plugin.name.clone(), marketplace_name.to_string()) {
                        Ok(plugin_id) => plugin_id,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "ignoring cached remote plugin recommendation entry"
                            );
                            continue;
                        }
                    };
                let display_name = if !plugin.release.display_name.trim().is_empty() {
                    plugin.release.display_name.trim().to_string()
                } else {
                    plugin.name.clone()
                };
                let description = plugin
                    .release
                    .interface
                    .short_description
                    .and_then(|value| {
                        let value = value.trim();
                        (!value.is_empty()).then(|| value.to_string())
                    })
                    .or_else(|| {
                        let value = plugin.release.description.trim();
                        (!value.is_empty()).then(|| value.to_string())
                    });
                plugins.push(super::RemoteDiscoverablePlugin {
                    config_id: plugin_id.as_key(),
                    remote_plugin_id: plugin.id,
                    name: display_name,
                    description,
                    has_skills: !plugin.release.skills.is_empty(),
                    app_ids: plugin.release.app_ids,
                    install_policy: plugin.installation_policy,
                    availability: plugin.availability,
                });
            }
            Ok(plugins)
        }
    }

    deserializer.deserialize_seq(RemoteDiscoverablePluginsVisitor)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RemotePluginCatalogCacheFreshness {
    Fresh,
    Stale,
}

#[derive(Debug, Clone)]
pub(super) struct CachedDirectoryPlugins {
    pub plugins: Vec<RemotePluginDirectoryItem>,
    pub freshness: RemotePluginCatalogCacheFreshness,
}

#[derive(Default)]
pub(crate) struct RemoteDiscoverablePluginsCache {
    state: RwLock<Option<CachedRemoteDiscoverablePlugins>>,
    load_lock: Mutex<()>,
}

struct CachedRemoteDiscoverablePlugins {
    path: PathBuf,
    identity: CatalogCacheFileIdentity,
    plugins: Arc<[super::RemoteDiscoverablePlugin]>,
}

#[derive(Clone, PartialEq, Eq)]
struct CatalogCacheFileIdentity {
    modified: SystemTime,
    length: u64,
}

impl RemoteDiscoverablePluginsCache {
    pub(crate) fn load_global(
        &self,
        codex_home: &Path,
        config: &RemotePluginServiceConfig,
        auth: &CodexAuth,
    ) -> Arc<[super::RemoteDiscoverablePlugin]> {
        let Some(cache_key) =
            RemotePluginCatalogCacheKey::new(config, auth, RemotePluginScope::Global, None)
        else {
            self.clear();
            return Arc::from([]);
        };
        let path = cache_path(codex_home, &cache_key);
        let Some(identity) = cache_file_identity(&path) else {
            self.clear();
            return Arc::from([]);
        };
        if let Some(plugins) = self.cached(&path, &identity) {
            return plugins;
        }

        // Avoid decoding the same large catalog concurrently on the first lookup or after a
        // refresh. Recheck after acquiring the lock because another caller may have filled it.
        let _load_guard = match self.load_lock.lock() {
            Ok(guard) => guard,
            Err(err) => err.into_inner(),
        };
        let Some(identity) = cache_file_identity(&path) else {
            self.clear();
            return Arc::from([]);
        };
        if let Some(plugins) = self.cached(&path, &identity) {
            return plugins;
        }

        let Some(plugins) = load_cached_remote_discoverable_plugins(
            codex_home,
            config,
            auth,
            RemotePluginScope::Global,
        ) else {
            self.clear();
            return Arc::from([]);
        };
        let plugins: Arc<[super::RemoteDiscoverablePlugin]> = plugins.into();
        if cache_file_identity(&path).as_ref() == Some(&identity) {
            self.store(path, identity, Arc::clone(&plugins));
        } else {
            self.clear();
        }
        plugins
    }

    fn cached(
        &self,
        path: &Path,
        identity: &CatalogCacheFileIdentity,
    ) -> Option<Arc<[super::RemoteDiscoverablePlugin]>> {
        let state = match self.state.read() {
            Ok(state) => state,
            Err(err) => err.into_inner(),
        };
        state.as_ref().and_then(|cached| {
            (cached.path.as_path() == path && &cached.identity == identity)
                .then(|| Arc::clone(&cached.plugins))
        })
    }

    fn store(
        &self,
        path: PathBuf,
        identity: CatalogCacheFileIdentity,
        plugins: Arc<[super::RemoteDiscoverablePlugin]>,
    ) {
        let mut state = match self.state.write() {
            Ok(state) => state,
            Err(err) => err.into_inner(),
        };
        *state = Some(CachedRemoteDiscoverablePlugins {
            path,
            identity,
            plugins,
        });
    }

    fn clear(&self) {
        let mut state = match self.state.write() {
            Ok(state) => state,
            Err(err) => err.into_inner(),
        };
        *state = None;
    }
}

fn cache_file_identity(path: &Path) -> Option<CatalogCacheFileIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(CatalogCacheFileIdentity {
        modified: metadata.modified().ok()?,
        length: metadata.len(),
    })
}

pub(crate) fn cached_directory_plugins_file_exists(
    codex_home: &Path,
    config: &RemotePluginServiceConfig,
    auth: &CodexAuth,
    scope: RemotePluginScope,
) -> bool {
    RemotePluginCatalogCacheKey::new(config, auth, scope, /*collection*/ None)
        .is_some_and(|cache_key| cache_path(codex_home, &cache_key).is_file())
}

fn load_cached_remote_discoverable_plugins(
    codex_home: &Path,
    config: &RemotePluginServiceConfig,
    auth: &CodexAuth,
    scope: RemotePluginScope,
) -> Option<Vec<super::RemoteDiscoverablePlugin>> {
    let cache_key =
        RemotePluginCatalogCacheKey::new(config, auth, scope, /*collection*/ None)?;
    let cache_path = cache_path(codex_home, &cache_key);
    let file = open_cache_file(&cache_path)?;
    let cache: RemoteDiscoverablePluginCatalogDiskCache =
        match serde_json::from_reader(BufReader::new(file)) {
            Ok(cache) => cache,
            Err(err) => {
                warn!(
                    cache_path = %cache_path.display(),
                    "failed to parse remote plugin catalog disk cache: {err}"
                );
                let _ = std::fs::remove_file(cache_path);
                return None;
            }
        };
    if cache.schema_version != REMOTE_PLUGIN_CATALOG_DISK_CACHE_SCHEMA_VERSION {
        let _ = std::fs::remove_file(cache_path);
        return None;
    }

    Some(cache.plugins)
}

fn open_cache_file(cache_path: &Path) -> Option<std::fs::File> {
    match std::fs::File::open(cache_path) {
        Ok(file) => Some(file),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            warn!(
                cache_path = %cache_path.display(),
                "failed to read remote plugin catalog disk cache: {err}"
            );
            None
        }
    }
}

pub(crate) fn load_cached_directory_plugins(
    codex_home: &Path,
    config: &RemotePluginServiceConfig,
    auth: &CodexAuth,
    scope: RemotePluginScope,
    collection: Option<&str>,
) -> Option<CachedDirectoryPlugins> {
    let cache_key = RemotePluginCatalogCacheKey::new(config, auth, scope, collection)?;
    let cache_path = cache_path(codex_home, &cache_key);
    let file = open_cache_file(&cache_path)?;
    let cache: RemotePluginCatalogDiskCache = match serde_json::from_reader(BufReader::new(file)) {
        Ok(cache) => cache,
        Err(err) => {
            warn!(
                cache_path = %cache_path.display(),
                "failed to parse remote plugin catalog disk cache: {err}"
            );
            let _ = std::fs::remove_file(cache_path);
            return None;
        }
    };
    if cache.schema_version != REMOTE_PLUGIN_CATALOG_DISK_CACHE_SCHEMA_VERSION {
        let _ = std::fs::remove_file(cache_path);
        return None;
    }

    let freshness = if is_fresh(cache.fetched_at, Utc::now()) {
        RemotePluginCatalogCacheFreshness::Fresh
    } else {
        RemotePluginCatalogCacheFreshness::Stale
    };
    Some(CachedDirectoryPlugins {
        plugins: cache.plugins,
        freshness,
    })
}

pub(crate) fn write_cached_directory_plugins(
    codex_home: &Path,
    config: &RemotePluginServiceConfig,
    auth: &CodexAuth,
    scope: RemotePluginScope,
    collection: Option<&str>,
    plugins: &[RemotePluginDirectoryItem],
) {
    let Some(cache_key) = RemotePluginCatalogCacheKey::new(config, auth, scope, collection) else {
        return;
    };
    let cache_path = cache_path(codex_home, &cache_key);
    let Ok(contents) = serde_json::to_string_pretty(&RemotePluginCatalogDiskCache {
        schema_version: REMOTE_PLUGIN_CATALOG_DISK_CACHE_SCHEMA_VERSION,
        fetched_at: Some(Utc::now()),
        plugins: plugins.to_vec(),
    }) else {
        return;
    };
    let _ = codex_utils_path::write_atomically(&cache_path, &contents);
}

pub(crate) fn remove_cached_directory_plugins(
    codex_home: &Path,
    config: &RemotePluginServiceConfig,
    auth: &CodexAuth,
    scope: RemotePluginScope,
    collection: Option<&str>,
) {
    let Some(cache_key) = RemotePluginCatalogCacheKey::new(config, auth, scope, collection) else {
        return;
    };
    let cache_path = cache_path(codex_home, &cache_key);
    match std::fs::remove_file(&cache_path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            warn!(
                cache_path = %cache_path.display(),
                "failed to remove remote plugin catalog disk cache: {err}"
            );
        }
    }
}

fn cache_path(codex_home: &Path, cache_key: &RemotePluginCatalogCacheKey) -> PathBuf {
    let cache_key_json = serde_json::to_vec(cache_key).unwrap_or_default();
    let mut cache_key_hash = 0xcbf29ce484222325_u64;
    for byte in cache_key_json {
        cache_key_hash ^= u64::from(byte);
        cache_key_hash = cache_key_hash.wrapping_mul(0x100000001b3);
    }
    codex_home
        .join(REMOTE_PLUGIN_CATALOG_DISK_CACHE_DIR)
        .join(format!("{cache_key_hash:016x}.json"))
}

fn is_fresh(fetched_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    let Some(fetched_at) = fetched_at else {
        return false;
    };
    let Ok(ttl) = chrono::Duration::from_std(REMOTE_PLUGIN_CATALOG_DISK_CACHE_TTL) else {
        return false;
    };
    let age = now.signed_duration_since(fetched_at);
    age >= chrono::Duration::zero() && age <= ttl
}

#[cfg(test)]
#[path = "catalog_cache_tests.rs"]
mod tests;
