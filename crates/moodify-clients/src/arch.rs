//! `.arch` JS module host (Phase 7). Port of `ArchModuleManager`:
//! CommonJS modules evaluated in QuickJS (the same engine family the
//! Android `.arch` host uses), with the C++ host shims ported
//! verbatim: the `__archNet` synchronous HTTP bridge behind the
//! Android `fetch()`/Promise surface, and the Android compatibility
//! wrapper adapting `(song, context)` signatures and result shapes.
//!
//! Each module lives on its own worker thread (QuickJS runtimes are
//! thread-affine and `!Send`); the manager sends jobs over a channel
//! and waits for replies, mirroring how the C++ pumps promise jobs on
//! the caller's loop. The manager implements
//! `moodify_audio::resolver::ArchProvider` (search + stream URL,
//! consulted between cache and yt-dlp) and exposes lyrics providers
//! for the Phase 4 lyrics race. Android-format packages verify the
//! manifest SHA-256 of the entry script; the host fetch (15 s
//! timeouts, buffered bodies) is the only network surface.

use moodify_audio::resolver::ArchProvider;
use moodify_core::{Track, TrackSource};
use moodify_storage::SettingsStore;
use rquickjs::{Ctx, Function, Object, Runtime, Value as JsValue};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const KNOWN_CAPABILITIES: [&str; 7] = [
    "searchTracks",
    "getTrackMetadata",
    "getAlbum",
    "getLyrics",
    "getCanvas",
    "getTrackStreamUrl",
    "getHiResStreamUrl",
];

#[derive(Clone, Debug, Default)]
pub struct ArchModuleInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub file_path: String,
    pub capabilities: Vec<String>,
    pub enabled: bool,
    pub loaded: bool,
    pub load_error: String,
}

// Port of kCommonJsBootstrap in ArchModuleManager.cpp.
const COMMONJS_BOOTSTRAP: &str = r#"
var module = { exports: {} };
var exports = module.exports;
var console = {
  log: function() { __archLog(Array.prototype.slice.call(arguments).join(' ')); },
  warn: function() { __archLog('WARN: ' + Array.prototype.slice.call(arguments).join(' ')); },
  error: function() { __archLog('ERR: ' + Array.prototype.slice.call(arguments).join(' ')); }
};
var __archNetRequestRaw = __archNetRequest;
var __archNetRequest = function(m, u, h, b) { return JSON.parse(__archNetRequestRaw(m, u, h, b)); };
function httpGet(url, headers) {
  return __archNetRequest('GET', url, JSON.stringify(headers || {}), '');
}
function httpPost(url, body, headers) {
  var payload = (typeof body === 'string') ? body : JSON.stringify(body || {});
  return __archNetRequest('POST', url, JSON.stringify(headers || {'Content-Type': 'application/json'}), payload);
}
function fetchJson(url, options) {
  var opts = options || {};
  var r = __archNetRequest(opts.method || 'GET', url, JSON.stringify(opts.headers || {}), opts.body || '');
  try { return JSON.parse(r.body); } catch (e) { return null; }
}
var __archSettingsForSearch = {};
if (typeof fetch === 'undefined') {
  var fetch = function(url, options) {
    var opts = options || {};
    var headers = {};
    var h = opts.headers;
    if (h) {
      if (typeof h.forEach === 'function') h.forEach(function(v, k) { headers[k] = v; });
      else if (Array.isArray(h)) h.forEach(function(p) { headers[p[0]] = p[1]; });
      else headers = h;
    }
    var body = '';
    if (opts.body != null) body = (typeof opts.body === 'string') ? opts.body : String(opts.body);
    var r = __archNetRequest(String(opts.method || 'GET').toUpperCase(), String(url), JSON.stringify(headers), body);
    if (r && r.error) return Promise.reject(new Error(String(r.error)));
    if (r && !r.ok && !r.status) return Promise.reject(new Error('Network request failed'));
    var bodyText = (r && r.body) || '';
    var hdrs = (r && r.headers) || {};
    return Promise.resolve({
      ok: !!(r && r.ok),
      status: (r && r.status) || 0,
      headers: {
        get: function(n) {
          var want = String(n).toLowerCase();
          for (var k in hdrs) if (k.toLowerCase() === want) return hdrs[k];
          return null;
        },
        forEach: function(cb) { for (var k in hdrs) cb(hdrs[k], k); }
      },
      text: function() { return Promise.resolve(bodyText); },
      json: function() { return Promise.resolve(JSON.parse(bodyText)); }
    });
  };
}
"#;

// Port of kAndroidCompatBootstrap in ArchModuleManager.cpp.
const ANDROID_COMPAT_BOOTSTRAP: &str = r#"
(function() {
  var ex = module.exports;
  function settingsFrom(arg) {
    var out = {};
    var s = (arg && arg.__archSettings) || __archSettingsForSearch || {};
    for (var k in s) out[k] = { value: s[k] };
    return out;
  }
  function songFrom(map) {
    map = map || {};
    var artist = map.artist || '';
    var durMs = (map.durationSec || 0) * 1000;
    return {
      id: map.id || null, title: map.title || '', artist: artist,
      artists: artist ? [artist] : [], album: map.album || null,
      albumId: map.albumId || null, duration: durMs, durationMs: durMs,
      durationSec: map.durationSec || 0,
      artworkUrl: map.artworkUrl || null, thumbnailUrl: map.artworkUrl || null,
      query: ((artist + ' - ' + (map.title || '')).trim()),
      explicit: null, year: null, trackNumber: null, discNumber: null
    };
  }
  function ctxFor(map) {
    var s = songFrom(map);
    return { settings: settingsFrom(map), song: s, track: s, metadata: s, item: s };
  }
  function chan(r, norm) {
    if (r && typeof r.then === 'function') return r.then(function(v) { return norm(v); });
    return norm(r);
  }
  function textOf(a) { return (a && typeof a === 'object') ? (a.name || '') : String(a == null ? '' : a); }
  function normLyrics(r) {
    if (typeof r === 'string') return r;
    if (Array.isArray(r)) {
      for (var i = 0; i < r.length; i++) { var n = normLyrics(r[i]); if (n) return n; }
      return '';
    }
    if (r && typeof r === 'object') {
      if (typeof r.lyrics === 'string') return r.lyrics;
      if (typeof r.text === 'string') return r.text;
    }
    return '';
  }
  function normTracks(r) {
    if (!r || typeof r !== 'object') return [];
    var arr = Array.isArray(r) ? r : (r.tracks || r.items || []);
    var out = [];
    for (var i = 0; i < arr.length; i++) {
      var t = arr[i];
      if (!t) continue;
      var artists = t.artists || (t.artist ? [t.artist] : []);
      var artistStr = Array.isArray(artists) ? artists.map(textOf).join(', ') : String(artists);
      var durSec = t.durationSec || Math.round((t.durationMs || ((t.duration || 0) * 1000)) / 1000);
      out.push({
        id: t.id || '', title: t.title || t.name || '', artist: artistStr,
        album: (t.album && typeof t.album === 'object') ? (t.album.title || t.album.name || '') : (t.album || ''),
        albumId: t.albumId || '', durationSec: durSec,
        artworkUrl: t.artworkUrl || t.thumbnailUrl || ''
      });
    }
    return out;
  }
  function normStream(r) {
    if (typeof r === 'string') return r;
    if (r && typeof r === 'object') return { url: r.url || r.streamUrl || '' };
    return '';
  }
  function normMeta(r) {
    if (!r || typeof r !== 'object') return {};
    var out = {};
    if (r.title) out.title = r.title;
    if (r.album) out.album = (typeof r.album === 'object') ? (r.album.title || r.album.name || '') : r.album;
    var artistStr = '';
    if (Array.isArray(r.artists)) artistStr = r.artists.map(textOf).join(', ');
    else if (r.artist) artistStr = String(r.artist);
    if (artistStr) out.artist = artistStr;
    if (r.artworkUrl) out.artworkUrl = r.artworkUrl;
    if (r.thumbnailUrl) out.artworkUrl = r.thumbnailUrl;
    return out;
  }
  function normCanvas(r) {
    if (typeof r === 'string') return r;
    if (r && typeof r === 'object') {
      return { url: r.videoUrl || r.videoUrlVertical || r.animated || r.animatedVertical || r.staticImage || r.url || '' };
    }
    return '';
  }
  var norms = {
    getLyrics: normLyrics, searchTracks: normTracks, getTrackStreamUrl: normStream,
    getTrackMetadata: normMeta, getCanvas: normCanvas
  };
  for (var name in norms) {
    (function(name) {
      var orig = ex[name];
      if (typeof orig !== 'function') return;
      var androidStyle = orig.length >= 2;
      ex[name] = function(arg) {
        var r;
        if (!androidStyle) {
          r = orig(arg);
        } else if (name === 'searchTracks') {
          r = orig(arg, 10, { settings: settingsFrom(arg), song: null });
        } else if (name === 'getTrackStreamUrl') {
          r = orig(arg && arg.id, undefined, ctxFor(arg));
        } else {
          r = orig(songFrom(arg), ctxFor(arg));
        }
        return chan(r, norms[name]);
      };
    })(name);
  }
})();
"#;

enum ArchJob {
    Init {
        script: String,
        reply: Sender<Result<Vec<String>, String>>,
    },
    Call {
        fn_name: String,
        arg: Value,
        settings: Map<String, Value>,
        search_query: Option<String>,
        reply: Sender<Option<Value>>,
    },
}

struct LoadedModule {
    info: ArchModuleInfo,
    jobs: Sender<ArchJob>,
    android_settings: Map<String, Value>,
}

fn worker_loop(rx: Receiver<ArchJob>) {
    let mut engine: Option<(Runtime, rquickjs::Context)> = None;
    for job in rx {
        match job {
            ArchJob::Init { script, reply } => {
                let result = init_engine(&script);
                match result {
                    Ok((runtime, context, capabilities)) => {
                        engine = Some((runtime, context));
                        let _ = reply.send(Ok(capabilities));
                    }
                    Err(error) => {
                        engine = None;
                        let _ = reply.send(Err(error));
                    }
                }
            }
            ArchJob::Call {
                fn_name,
                arg,
                settings,
                search_query,
                reply,
            } => {
                let result = engine.as_ref().and_then(|(_runtime, context)| {
                    call_in_engine(context, &fn_name, arg, &settings, search_query.as_deref())
                });
                let _ = reply.send(result);
            }
        }
    }
}

fn init_engine(script: &str) -> Result<(Runtime, rquickjs::Context, Vec<String>), String> {
    let runtime = Runtime::new().map_err(|e| format!("{e:?}"))?;
    let context = rquickjs::Context::full(&runtime).map_err(|e| format!("{e:?}"))?;
    let capabilities = context.with(|ctx| -> Result<Vec<String>, String> {
        register_host_fns(&ctx)?;
        ctx.eval::<(), _>(COMMONJS_BOOTSTRAP)
            .map_err(|e| format!("{e:?}"))?;
        ctx.eval::<(), _>(script)
            .map_err(|e| format!("{e:?}"))?;
        ctx.eval::<(), _>(ANDROID_COMPAT_BOOTSTRAP)
            .map_err(|e| format!("{e:?}"))?;
        let eval_result: String = ctx
            .eval("['searchTracks','getTrackMetadata','getAlbum','getLyrics','getCanvas','getTrackStreamUrl','getHiResStreamUrl'].filter(function(n){return typeof module.exports[n]==='function'}).join(',')")
            .map_err(|e| format!("{e:?}"))?;
        Ok(eval_result
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect())
    })?;
    Ok((runtime, context, capabilities))
}

fn call_in_engine(
    context: &rquickjs::Context,
    fn_name: &str,
    arg: Value,
    settings: &Map<String, Value>,
    search_query: Option<&str>,
) -> Option<Value> {
    context.with(|ctx| -> Option<Value> {
        let globals = ctx.globals();
        globals
            .set(
                "__archSettingsForSearch",
                js_value_from_json(ctx.clone(), &Value::Object(settings.clone())).ok()?,
            )
            .ok()?;
        let result: JsValue<'_> = if let Some(query) = search_query {
            let module_obj: Object<'_> = globals.get("module").ok()?;
            let exports: Object<'_> = module_obj.get("exports").ok()?;
            let func: Function<'_> = exports.get("searchTracks").ok()?;
            match func.call((query,)) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("[arch] searchTracks call failed: {error:?}");
                    return None;
                }
            }
        } else {
            let mut arg = arg;
            if let Some(obj) = arg.as_object_mut() {
                obj.insert("__archSettings".to_string(), Value::Object(settings.clone()));
            }
            let arg_json = serde_json::to_string(&arg).ok()?;
            globals
                .set(
                    "__archArgJson",
                    rquickjs::String::from_str(ctx.clone(), &arg_json).ok()?,
                )
                .ok()?;
            ctx.eval::<JsValue<'_>, _>(format!(
                "(function(){{ var arg = JSON.parse(__archArgJson); return module.exports[{fn_name:?}](arg); }})()"
            ))
            .ok()?
        };
        settle_promise(ctx.clone(), result)
    })
}

pub struct ArchModuleManager {
    modules_dir: PathBuf,
    settings: SettingsStore,
    loaded: Mutex<Vec<LoadedModule>>,
    infos: Mutex<Vec<ArchModuleInfo>>,
}

impl ArchModuleManager {
    pub fn new(modules_dir: impl Into<PathBuf>, settings: SettingsStore) -> Self {
        let manager = ArchModuleManager {
            modules_dir: modules_dir.into(),
            settings,
            loaded: Mutex::new(Vec::new()),
            infos: Mutex::new(Vec::new()),
        };
        manager.reload_modules();
        manager
    }

    /// Shared-owner constructor (the App holds the manager in an `Arc`
    /// so the resolver and lyrics providers can share it).
    pub fn shared(
        modules_dir: impl Into<PathBuf>,
        settings: SettingsStore,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::new(modules_dir, settings))
    }

    pub fn modules_dir(&self) -> &Path {
        &self.modules_dir
    }

    pub fn modules(&self) -> Vec<ArchModuleInfo> {
        self.infos.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn reload_modules(&self) {
        let mut loaded: Vec<LoadedModule> = Vec::new();
        let mut infos: Vec<ArchModuleInfo> = Vec::new();
        let _ = std::fs::create_dir_all(&self.modules_dir);
        let mut entries: Vec<PathBuf> = Vec::new();
        if let Ok(read) = std::fs::read_dir(&self.modules_dir) {
            for entry in read.flatten() {
                entries.push(entry.path());
            }
        }
        entries.sort();
        for path in entries {
            let is_module = if path.is_dir() {
                true
            } else {
                matches!(
                    path.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.to_lowercase())
                        .as_deref(),
                    Some("js") | Some("arch")
                )
            };
            if !is_module {
                continue;
            }
            match self.load_single_module(&path) {
                Ok(module) => {
                    infos.push(module.info.clone());
                    loaded.push(module);
                }
                Err(info) => infos.push(info),
            }
        }
        if let Ok(mut slot) = self.loaded.lock() {
            *slot = loaded;
        }
        if let Ok(mut slot) = self.infos.lock() {
            *slot = infos;
        }
    }

    pub fn set_module_enabled(&self, module_id: &str, enabled: bool) {
        self.settings
            .set_bool(&format!("archModules/{module_id}/enabled"), enabled);
        if let Ok(mut infos) = self.infos.lock() {
            for info in infos.iter_mut() {
                if info.id == module_id {
                    info.enabled = enabled;
                }
            }
        }
        if let Ok(mut loaded) = self.loaded.lock() {
            for module in loaded.iter_mut() {
                if module.info.id == module_id {
                    module.info.enabled = enabled;
                }
            }
        }
    }

    pub fn import_module_file(&self, source: &Path) -> Result<(), String> {
        if !source.is_file() {
            return Err("File does not exist.".into());
        }
        let _ = std::fs::create_dir_all(&self.modules_dir);
        let suffix = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_lowercase();
        if suffix == "js" {
            let target = self
                .modules_dir
                .join(source.file_name().unwrap_or_default());
            let _ = std::fs::remove_file(&target);
            std::fs::copy(source, &target).map_err(|e| {
                format!(
                    "Could not copy JS module into {}: {e}",
                    self.modules_dir.display()
                )
            })?;
            self.reload_modules();
            return Ok(());
        }
        let bytes = std::fs::read(source)
            .map_err(|e| format!("Could not read {}: {e}", source.display()))?;
        if bytes.starts_with(b"PK") {
            let stem = source
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "module".to_string());
            let unpack_dir = self.modules_dir.join(&stem);
            let _ = std::fs::remove_dir_all(&unpack_dir);
            unpack_zip(&bytes, &unpack_dir)
                .map_err(|e| format!("Failed to unpack .arch archive: {e}"))?;
            self.reload_modules();
            return Ok(());
        }
        let target = self.modules_dir.join(format!(
            "{}.js",
            source.file_stem().unwrap_or_default().to_string_lossy()
        ));
        let _ = std::fs::remove_file(&target);
        std::fs::copy(source, &target).map_err(|e| {
            format!(
                "Could not copy module into {}: {e}",
                self.modules_dir.display()
            )
        })?;
        self.reload_modules();
        Ok(())
    }

    #[allow(clippy::result_large_err)] // ArchModuleInfo is the error payload (keeps load failures in modules())
    fn load_single_module(&self, path: &Path) -> Result<LoadedModule, ArchModuleInfo> {
        let mut info = ArchModuleInfo {
            version: "1.0".into(),
            file_path: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut android_settings: Map<String, Value> = Map::new();
        let mut android_sha256 = String::new();
        let mut entry_js = path.to_path_buf();

        let suffix = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_lowercase();
        if path.is_file() && suffix == "arch" {
            let bytes = match std::fs::read(path) {
                Ok(bytes) => bytes,
                Err(_) => {
                    info.id = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    info.name = info.id.clone();
                    info.load_error = "Cannot read .arch archive.".into();
                    return Err(info);
                }
            };
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "module".to_string());
            let unpack_dir = std::env::temp_dir().join("moodify-arch").join(&stem);
            let _ = std::fs::remove_dir_all(&unpack_dir);
            if unpack_zip(&bytes, &unpack_dir).is_err() {
                info.id = stem.clone();
                info.name = stem;
                info.load_error = "Failed to unpack .arch archive.".into();
                return Err(info);
            }
            return self.load_single_module(&unpack_dir).map(|mut module| {
                module.info.file_path = path.to_string_lossy().into_owned();
                module
            });
        }

        if path.is_dir() {
            info.id = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut entry = path.join("index.js");
            if !entry.is_file() {
                if let Ok(mut names) = list_js_files(path) {
                    names.sort();
                    if let Some(first) = names.into_iter().next() {
                        entry = first;
                    }
                }
            }
            let manifest_path = path.join("manifest.json");
            if manifest_path.is_file() {
                if let Ok(bytes) = std::fs::read(&manifest_path) {
                    if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                        if let Some(obj) = value.as_object() {
                            let android_module =
                                obj.get("module").and_then(|v| v.as_object()).cloned();
                            let is_android = android_module.is_some()
                                && obj.get("format").and_then(|v| v.as_str())
                                    == Some("moodify.module");
                            if let Some(module_obj) = android_module.filter(|_| is_android) {
                                if let Some(id) = module_obj.get("id").and_then(|v| v.as_str()) {
                                    if !id.is_empty() {
                                        info.id = id.to_string();
                                    }
                                }
                                let display = module_obj
                                    .get("displayName")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .or_else(|| module_obj.get("name").and_then(|v| v.as_str()));
                                if let Some(name) = display {
                                    info.name = name.to_string();
                                }
                                if let Some(version) =
                                    module_obj.get("version").and_then(|v| v.as_str())
                                {
                                    if !version.is_empty() {
                                        info.version = version.to_string();
                                    }
                                }
                                info.author = module_obj
                                    .get("author")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                info.description = module_obj
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                if let Some(entry_name) = obj.get("entry").and_then(|v| v.as_str())
                                {
                                    if !entry_name.is_empty() {
                                        entry = path.join(entry_name);
                                    }
                                }
                                android_sha256 = obj
                                    .get("sha256")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .trim()
                                    .to_lowercase();
                                if let Some(settings_value) = module_obj.get("settings") {
                                    android_settings =
                                        self.parse_android_settings(&info.id, settings_value);
                                }
                            } else {
                                if let Some(id) = obj.get("id").and_then(|v| v.as_str()) {
                                    if !id.is_empty() {
                                        info.id = id.to_string();
                                    }
                                }
                                if let Some(name) = obj.get("name").and_then(|v| v.as_str()) {
                                    if !name.is_empty() {
                                        info.name = name.to_string();
                                    }
                                }
                                if let Some(version) = obj.get("version").and_then(|v| v.as_str()) {
                                    if !version.is_empty() {
                                        info.version = version.to_string();
                                    }
                                }
                                info.author = obj
                                    .get("author")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                info.description = obj
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                if let Some(main_rel) = obj.get("main").and_then(|v| v.as_str()) {
                                    if !main_rel.is_empty() {
                                        entry = path.join(main_rel);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            entry_js = entry;
        } else {
            info.id = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        if info.name.is_empty() {
            info.name = info.id.clone();
        }
        info.enabled = self
            .settings
            .get_bool(&format!("archModules/{}/enabled", info.id))
            .unwrap_or(true);

        if !entry_js.is_file() {
            info.load_error = "Missing JavaScript entry point.".into();
            return Err(info);
        }
        let script_bytes = match std::fs::read(&entry_js) {
            Ok(bytes) => bytes,
            Err(_) => {
                info.load_error = "Cannot read module script.".into();
                return Err(info);
            }
        };
        if !android_sha256.is_empty() {
            let actual = hex_lower(&Sha256::digest(&script_bytes));
            if actual != android_sha256 {
                info.load_error = "Script SHA-256 does not match the package manifest.".into();
                return Err(info);
            }
        }
        let script = String::from_utf8_lossy(&script_bytes)
            .trim_start_matches('\u{feff}')
            .to_string();

        let (job_tx, job_rx) = channel::<ArchJob>();
        std::thread::spawn(move || worker_loop(job_rx));
        let (reply_tx, reply_rx) = channel::<Result<Vec<String>, String>>();
        if job_tx
            .send(ArchJob::Init {
                script,
                reply: reply_tx,
            })
            .is_err()
        {
            info.load_error = "module worker failed to start".into();
            return Err(info);
        }
        match reply_rx.recv() {
            Ok(Ok(capabilities)) => {
                info.capabilities = capabilities;
                info.loaded = true;
                info.load_error = String::new();
                Ok(LoadedModule {
                    info,
                    jobs: job_tx,
                    android_settings,
                })
            }
            Ok(Err(error)) => {
                info.load_error = error;
                Err(info)
            }
            Err(_) => {
                info.load_error = "module worker died during load".into();
                Err(info)
            }
        }
    }

    fn parse_android_settings(
        &self,
        module_id: &str,
        settings_value: &Value,
    ) -> Map<String, Value> {
        let mut out: Map<String, Value> = Map::new();
        let apply = |out: &mut Map<String, Value>, key: &str, decl: &Value| {
            if key.is_empty() {
                return;
            }
            let mut value = decl.get("defaultValue").cloned().unwrap_or(Value::Null);
            let qkey = format!("archModules/{module_id}/settings/{key}");
            if let Some(raw) = self.settings.get_string(&qkey) {
                value = match self.settings.value(&qkey) {
                    Some(moodify_storage::SettingsValue::Str(s)) => Value::String(s),
                    _ => Value::String(raw),
                };
            }
            out.insert(key.to_string(), value);
        };
        match settings_value {
            Value::Object(obj) => {
                for (key, decl) in obj {
                    apply(&mut out, key, decl);
                }
            }
            Value::Array(items) => {
                for decl in items {
                    let key = decl.get("key").and_then(|v| v.as_str()).unwrap_or_default();
                    apply(&mut out, key, decl);
                }
            }
            _ => {}
        }
        out
    }

    fn call_module(&self, module: &LoadedModule, fn_name: &str, arg: Value) -> Option<Value> {
        if !module.info.enabled || !module.info.loaded {
            return None;
        }
        self.call_worker(
            module,
            ArchJob::Call {
                fn_name: fn_name.to_string(),
                arg,
                settings: module.android_settings.clone(),
                search_query: None,
                reply: channel().0,
            },
        )
    }

    fn call_worker(&self, module: &LoadedModule, job_template: ArchJob) -> Option<Value> {
        // Jobs carry their own reply sender; rebuild with a fresh one here
        // by matching the template (kept simple: only Call jobs reach this).
        let (reply_tx, reply_rx) = channel::<Option<Value>>();
        let job = match job_template {
            ArchJob::Call {
                fn_name,
                arg,
                settings,
                search_query,
                ..
            } => ArchJob::Call {
                fn_name,
                arg,
                settings,
                search_query,
                reply: reply_tx,
            },
            ArchJob::Init { .. } => return None,
        };
        module.jobs.send(job).ok()?;
        reply_rx.recv().ok().flatten()
    }

    pub fn search_tracks(&self, query: &str) -> Vec<Track> {
        let mut out = Vec::new();
        let modules = self
            .loaded
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|m| {
                        m.info.enabled && m.info.capabilities.iter().any(|c| c == "searchTracks")
                    })
                    .map(|m| (m.jobs.clone(), m.info.clone(), m.android_settings.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (jobs, info, android_settings) in modules {
            let probe = LoadedModule {
                info: info.clone(),
                jobs: jobs.clone(),
                android_settings,
            };
            if let Some(Value::Array(items)) = self.call_worker_search(&probe, query) {
                for item in items {
                    let track = map_to_track(&item);
                    if !track.title.is_empty() {
                        out.push(track);
                    }
                }
            }
        }
        out
    }

    fn call_worker_search(&self, module: &LoadedModule, query: &str) -> Option<Value> {
        let (reply_tx, reply_rx) = channel::<Option<Value>>();
        module
            .jobs
            .send(ArchJob::Call {
                fn_name: "searchTracks".to_string(),
                arg: Value::Null,
                settings: module.android_settings.clone(),
                search_query: Some(query.to_string()),
                reply: reply_tx,
            })
            .ok()?;
        reply_rx.recv().ok().flatten()
    }

    fn with_modules<R>(&self, f: impl FnOnce(&[LoadedModule]) -> R) -> R {
        let guard = self.loaded.lock().unwrap_or_else(|p| p.into_inner());
        f(&guard)
    }

    pub fn get_track_metadata(&self, track: &Track) -> Option<Track> {
        let mut enriched: Option<Track> = None;
        self.with_modules(|modules| {
            for module in modules {
                if !module.info.enabled
                    || !module
                        .info
                        .capabilities
                        .iter()
                        .any(|c| c == "getTrackMetadata")
                {
                    continue;
                }
                if let Some(Value::Object(res)) =
                    self.call_module(module, "getTrackMetadata", track_to_json(track))
                {
                    let mut candidate = track.clone();
                    apply_metadata(&mut candidate, &res);
                    if candidate.title != track.title
                        || candidate.artist != track.artist
                        || candidate.album != track.album
                        || candidate.artwork_url != track.artwork_url
                        || candidate.year != track.year
                        || candidate.genre != track.genre
                    {
                        enriched = Some(candidate);
                        return;
                    }
                }
            }
        });
        enriched
    }

    pub fn get_album(&self, album_id: &str, title: &str, artist: &str) -> Vec<Track> {
        let mut result = Vec::new();
        self.with_modules(|modules| {
            for module in modules {
                if !module.info.enabled || !module.info.capabilities.iter().any(|c| c == "getAlbum")
                {
                    continue;
                }
                let arg = json!({"albumId": album_id, "title": title, "artist": artist});
                let tracks: Vec<Track> = match self.call_module(module, "getAlbum", arg) {
                    Some(Value::Array(items)) => items
                        .iter()
                        .map(map_to_track)
                        .filter(|t| !t.title.is_empty())
                        .collect(),
                    _ => Vec::new(),
                };
                if !tracks.is_empty() {
                    result = tracks;
                    return;
                }
            }
        });
        result
    }

    pub fn get_lyrics(&self, track: &Track) -> Option<(String, String)> {
        let mut result: Option<(String, String)> = None;
        self.with_modules(|modules| {
            for module in modules {
                if !module.info.enabled
                    || !module.info.capabilities.iter().any(|c| c == "getLyrics")
                {
                    continue;
                }
                let Some(value) = self.call_module(module, "getLyrics", track_to_json(track))
                else {
                    continue;
                };
                let text = match &value {
                    Value::String(s) => s.trim().to_string(),
                    Value::Object(obj) => obj
                        .get("lyrics")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    _ => String::new(),
                };
                if !text.is_empty() {
                    result = Some((text, module.info.name.clone()));
                    return;
                }
            }
        });
        result
    }

    pub fn get_canvas(&self, track: &Track) -> Option<String> {
        let mut result: Option<String> = None;
        self.with_modules(|modules| {
            for module in modules {
                if !module.info.enabled
                    || !module.info.capabilities.iter().any(|c| c == "getCanvas")
                {
                    continue;
                }
                if let Some(value) = self.call_module(module, "getCanvas", track_to_json(track)) {
                    let url = match &value {
                        Value::String(s) => s.trim().to_string(),
                        Value::Object(obj) => obj
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .trim()
                            .to_string(),
                        _ => String::new(),
                    };
                    if !url.is_empty() {
                        result = Some(url);
                        return;
                    }
                }
            }
        });
        result
    }

    fn stream_url_for(&self, track: &Track, capability: &str) -> String {
        let mut found = String::new();
        self.with_modules(|modules| {
            for module in modules {
                if !module.info.enabled || !module.info.capabilities.iter().any(|c| c == capability)
                {
                    continue;
                }
                if let Some(value) = self.call_module(module, capability, track_to_json(track)) {
                    let url = match &value {
                        Value::String(s) => s.trim().to_string(),
                        Value::Object(obj) => obj
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .trim()
                            .to_string(),
                        _ => String::new(),
                    };
                    if !url.is_empty() {
                        found = url;
                        return;
                    }
                }
            }
        });
        found
    }

    pub fn get_track_stream_url(&self, track: &Track) -> String {
        self.stream_url_for(track, "getTrackStreamUrl")
    }

    pub fn get_hi_res_stream_url(&self, track: &Track) -> String {
        self.stream_url_for(track, "getHiResStreamUrl")
    }

    /// Lyrics-provider adapters for every enabled module exposing
    /// `getLyrics` (module id as provider id, display name as label).
    pub fn lyrics_providers(
        self: &std::sync::Arc<Self>,
    ) -> Vec<std::sync::Arc<dyn crate::lyrics::LyricsProvider>> {
        let infos = self.with_modules(|modules| {
            modules
                .iter()
                .filter(|m| m.info.enabled && m.info.capabilities.iter().any(|c| c == "getLyrics"))
                .map(|m| (m.info.id.clone(), m.info.name.clone()))
                .collect::<Vec<_>>()
        });
        infos
            .into_iter()
            .map(|(id, name)| {
                let provider: std::sync::Arc<dyn crate::lyrics::LyricsProvider> =
                    std::sync::Arc::new(ArchLyricsProvider {
                        manager: self.clone(),
                        id,
                        name,
                    });
                provider
            })
            .collect()
    }
}

struct ArchLyricsProvider {
    manager: std::sync::Arc<ArchModuleManager>,
    id: String,
    name: String,
}

#[async_trait::async_trait]
impl crate::lyrics::LyricsProvider for ArchLyricsProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn fetch(&self, query: &crate::lyrics::LyricsQuery) -> Option<crate::lyrics::LyricsHit> {
        let manager = self.manager.clone();
        let name = self.name.clone();
        let track = Track {
            title: query.title.clone(),
            artist: query.artist.clone(),
            album: query.album.clone(),
            duration_sec: query.duration_sec,
            id: query.video_id.clone(),
            ..Default::default()
        };
        let (text, _provider) = tokio::task::spawn_blocking(move || manager.get_lyrics(&track))
            .await
            .ok()??;
        let format = crate::lyrics::detect_format(&text);
        let synced = matches!(
            format,
            crate::lyrics::LyricsFormat::Lrc | crate::lyrics::LyricsFormat::Ttml
        );
        Some(crate::lyrics::LyricsHit {
            text,
            format,
            provider: name,
            synced,
        })
    }
}

impl ArchProvider for ArchModuleManager {
    fn search_tracks(&self, query: &str) -> Vec<Track> {
        ArchModuleManager::search_tracks(self, query)
    }

    fn track_stream_url(&self, track: &Track) -> Option<String> {
        let url = self.get_track_stream_url(track);
        (!url.is_empty()).then_some(url)
    }
}

fn list_js_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("js"))
            .unwrap_or(false)
        {
            out.push(path);
        }
    }
    Ok(out)
}

fn register_host_fns(ctx: &Ctx<'_>) -> Result<(), String> {
    let globals = ctx.globals();
    globals
        .set(
            "__archLog",
            Function::new(ctx.clone(), |message: String| {
                eprintln!("[arch-module] {message}");
            })
            .map_err(|e| format!("{e:?}"))?,
        )
        .map_err(|e| format!("{e:?}"))?;
    let request = Function::new(
        ctx.clone(),
        |_ctx: Ctx<'_>,
         method: String,
         url: String,
         headers_json: String,
         body: String|
         -> Result<String, rquickjs::Error> {
            let (ok, status, text, error) = arch_http_request(&method, &url, &headers_json, &body);
            let mut payload = json!({
                "ok": ok,
                "status": status,
                "body": text,
                "headers": {},
            });
            if !error.is_empty() {
                payload["error"] = Value::String(error);
            }
            Ok(payload.to_string())
        },
    )
    .map_err(|e| format!("{e:?}"))?;
    globals
        .set("__archNetRequest", request)
        .map_err(|e| format!("{e:?}"))?;
    Ok(())
}

fn arch_http_request(
    method: &str,
    url: &str,
    headers_json: &str,
    body: &str,
) -> (bool, i32, String, String) {
    if url.trim().is_empty() {
        return (false, 0, String::new(), "empty url".into());
    }
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(client) => client,
        Err(err) => return (false, 0, String::new(), err.to_string()),
    };
    let mut request = match method.trim().to_uppercase().as_str() {
        "POST" => client.post(url),
        _ => client.get(url),
    }
    .header("User-Agent", "MusicPlayer-ArchRuntime/1.0");
    if let Ok(Value::Object(headers)) = serde_json::from_str::<Value>(headers_json) {
        for (key, value) in headers {
            if let Some(text) = value.as_str() {
                request = request.header(key, text);
            }
        }
    }
    if method.trim().eq_ignore_ascii_case("POST") {
        request = request.body(body.to_string());
    }
    match request.send() {
        Ok(response) => {
            let status = response.status().as_u16() as i32;
            let ok = response.status().is_success();
            match response.text() {
                Ok(text) => (ok, status, text, String::new()),
                Err(err) => (false, status, String::new(), err.to_string()),
            }
        }
        Err(err) => (false, 0, String::new(), err.to_string()),
    }
}

fn settle_promise<'js>(ctx: Ctx<'js>, value: JsValue<'js>) -> Option<Value> {
    if !value.is_object() {
        return js_value_to_json(&value);
    }
    let Some(object) = value.as_object() else {
        return js_value_to_json(&value);
    };
    let then_value: JsValue<'_> = object.get("then").ok()?;
    if !then_value.is_function() {
        return js_value_to_json(&value);
    }
    let globals = ctx.globals();
    if let Err(error) = globals.set("__archPromise", value.clone()) {
        eprintln!("[arch] settle set promise failed: {error:?}");
        return None;
    }
    if let Err(error) = ctx.eval::<(), _>(
        "var __archSettle={done:false,result:undefined,error:''}; var __archRegError='';\
         try { __archPromise.then(function(r){__archSettle.done=true;__archSettle.result=r;},\
         function(e){__archSettle.done=true;__archSettle.error=String(e);}); }\
         catch (e) { __archRegError = String(e); }",
    ) {
        eprintln!("[arch] settle register failed: {error:?}");
        return None;
    }
    let reg_error: String = ctx.eval("__archRegError || ''").unwrap_or_default();
    if !reg_error.is_empty() {
        eprintln!("[arch] settle register threw: {reg_error}");
        return None;
    }
    let started = Instant::now();
    loop {
        while ctx.execute_pending_job() {}
        let done: bool = ctx
            .eval("__archSettle && __archSettle.done === true")
            .unwrap_or(false);
        if done {
            break;
        }
        if started.elapsed() > Duration::from_secs(20) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let error: String = ctx.eval("__archSettle.error || ''").unwrap_or_default();
    if !error.is_empty() {
        return None;
    }
    let result: JsValue<'_> = ctx.eval("__archSettle.result").ok()?;
    js_value_to_json(&result)
}

fn js_value_from_json<'js>(ctx: Ctx<'js>, value: &Value) -> Result<JsValue<'js>, rquickjs::Error> {
    match value {
        Value::Null => Ok(JsValue::new_null(ctx)),
        Value::Bool(b) => Ok(JsValue::new_bool(ctx, *b)),
        Value::Number(number) => Ok(JsValue::new_number(ctx, number.as_f64().unwrap_or(0.0))),
        Value::String(text) => Ok(rquickjs::String::from_str(ctx, text)?.into_value()),
        Value::Array(items) => {
            let array = rquickjs::Array::new(ctx.clone())?;
            for (index, item) in items.iter().enumerate() {
                array.set(index, js_value_from_json(ctx.clone(), item)?)?;
            }
            Ok(array.into_value())
        }
        Value::Object(map) => {
            let object = Object::new(ctx.clone())?;
            for (key, item) in map {
                object.set(key.as_str(), js_value_from_json(ctx.clone(), item)?)?;
            }
            Ok(object.into_value())
        }
    }
}

fn js_value_to_json(value: &JsValue<'_>) -> Option<Value> {
    js_value_to_json_depth(value, 0)
}

fn js_value_to_json_depth(value: &JsValue<'_>, depth: usize) -> Option<Value> {
    if depth > 24 {
        return Some(Value::Null);
    }
    if value.is_null() || value.is_undefined() {
        return Some(Value::Null);
    }
    if let Some(b) = value.as_bool() {
        return Some(Value::Bool(b));
    }
    if let Some(i) = value.as_int() {
        return Some(json!(i));
    }
    if let Some(f) = value.as_float().or_else(|| value.as_number()) {
        return serde_json::Number::from_f64(f).map(Value::Number);
    }
    if let Some(text) = value.as_string() {
        return Some(Value::String(text.to_string().ok()?));
    }
    if let Some(array) = value.as_array() {
        let mut out = Vec::new();
        for index in 0..array.len() {
            let item: JsValue<'_> = array.get(index).ok()?;
            out.push(js_value_to_json_depth(&item, depth + 1)?);
        }
        return Some(Value::Array(out));
    }
    if let Some(object) = value.as_object() {
        let mut out = Map::new();
        for pair in object.props::<String, JsValue<'_>>() {
            let Ok((key, item)) = pair else { continue };
            out.insert(key, js_value_to_json_depth(&item, depth + 1)?);
        }
        return Some(Value::Object(out));
    }
    Some(Value::Null)
}

pub fn track_to_json(track: &Track) -> Value {
    json!({
        "id": track.id,
        "title": track.title,
        "artist": track.artist,
        "album": track.album,
        "albumId": track.album_id,
        "durationSec": track.duration_sec,
        "artworkUrl": track.artwork_url,
        "source": if track.source == TrackSource::Spotify { "spotify" } else { "youtube" },
    })
}

pub fn map_to_track(value: &Value) -> Track {
    let Some(obj) = value.as_object() else {
        return Track::default();
    };
    let get_str = |key: &str| {
        obj.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    Track {
        source: if get_str("source").eq_ignore_ascii_case("spotify") {
            TrackSource::Spotify
        } else {
            TrackSource::YouTube
        },
        id: get_str("id"),
        title: get_str("title"),
        artist: get_str("artist"),
        album: get_str("album"),
        album_id: get_str("albumId"),
        duration_sec: obj.get("durationSec").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
        artwork_url: get_str("artworkUrl"),
        canvas_url: get_str("canvasUrl"),
        ..Default::default()
    }
}

fn apply_metadata(track: &mut Track, res: &Map<String, Value>) {
    let get_str = |key: &str| res.get(key).and_then(|v| v.as_str()).unwrap_or_default();
    if !get_str("title").is_empty() {
        track.title = get_str("title").to_string();
    }
    if !get_str("artist").is_empty() {
        track.artist = get_str("artist").to_string();
    }
    if !get_str("album").is_empty() {
        track.album = get_str("album").to_string();
    }
    if !get_str("artworkUrl").is_empty() {
        track.artwork_url = get_str("artworkUrl").to_string();
    }
    if !get_str("canvasUrl").is_empty() {
        track.canvas_url = get_str("canvasUrl").to_string();
    }
    let year = res.get("year").and_then(|v| v.as_i64()).unwrap_or(0);
    if year > 0 {
        track.year = year as i32;
    }
    if !get_str("genre").is_empty() {
        track.genre = get_str("genre").to_string();
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Minimal ZIP reader for `.arch` packages (stored + deflated entries,
/// local-file-header walk). Rejects absolute/traversal entry names.
pub fn unpack_zip(bytes: &[u8], dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let mut offset = 0usize;
    let mut written = 0usize;
    while offset + 30 <= bytes.len() {
        if &bytes[offset..offset + 4] != b"PK\x03\x04" {
            break;
        }
        let method = u16::from_le_bytes([bytes[offset + 8], bytes[offset + 9]]);
        let compressed_size = u32::from_le_bytes([
            bytes[offset + 18],
            bytes[offset + 19],
            bytes[offset + 20],
            bytes[offset + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([bytes[offset + 26], bytes[offset + 27]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[offset + 28], bytes[offset + 29]]) as usize;
        let name_start = offset + 30;
        let data_start = name_start + name_len + extra_len;
        if data_start + compressed_size > bytes.len() || name_start + name_len > bytes.len() {
            return Err("truncated zip entry".into());
        }
        let name = String::from_utf8_lossy(&bytes[name_start..name_start + name_len]).into_owned();
        let data = &bytes[data_start..data_start + compressed_size];
        let content: Vec<u8> = match method {
            0 => data.to_vec(),
            8 => {
                let mut decoder = flate2::read::DeflateDecoder::new(data);
                let mut out = Vec::new();
                decoder
                    .read_to_end(&mut out)
                    .map_err(|e| format!("deflate: {e}"))?;
                out
            }
            other => return Err(format!("unsupported zip compression method {other}")),
        };
        if !name.is_empty() && !name.starts_with('/') && !name.contains("..") && !name.contains(':')
        {
            let target = dest_dir.join(&name);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&target, &content).map_err(|e| e.to_string())?;
            written += 1;
        }
        offset = data_start + compressed_size;
    }
    if written == 0 {
        return Err("no entries unpacked".into());
    }
    Ok(())
}

/// Writes a minimal stored-entry ZIP (packager helper + tests;
/// `.arch` readers accept stored entries).
pub fn pack_zip_stored(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let crc = crc32(data);
        let offset = out.len() as u32;
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_settings() -> SettingsStore {
        SettingsStore::with_root(format!(
            r"Software\MoodifyRustPortTest\Arch{}",
            std::process::id()
        ))
    }

    fn write_module(dir: &Path, manifest: &str, js: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("manifest.json"), manifest).unwrap();
        std::fs::write(dir.join("provider.js"), js).unwrap();
    }

    #[test]
    fn loads_promise_chain_module_and_calls_capabilities() {
        let base = std::env::temp_dir().join(format!("moodify-arch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let modules_dir = base.join("modules");
        let module_dir = modules_dir.join("staticmod");
        let js = r#"
module.exports = {
  searchTracks: function(query) {
    return Promise.resolve([{id: "v1", title: "Song " + query, artist: "Artist", durationSec: 180}]);
  },
  getLyrics: function(song, context) {
    return Promise.resolve({ format: 'lrc', lyrics: '[00:01.00]hello ' + song.title });
  },
  getTrackStreamUrl: function(id, quality, context) {
    return Promise.resolve('https://example.invalid/' + id + '.m4a');
  }
};
"#;
        write_module(
            &module_dir,
            r#"{"format":"moodify.module","formatVersion":1,"apiVersion":1,"entry":"provider.js","module":{"id":"party.static","name":"Static Test","version":"1.0.0","type":["lyrics_provider","track_provider"],"capabilities":["searchTracks","getLyrics","getTrackStreamUrl"]}}"#,
            js,
        );
        let manager = ArchModuleManager::shared(&modules_dir, test_settings());
        let infos = manager.modules();
        assert_eq!(infos.len(), 1, "infos: {infos:?}");
        assert_eq!(infos[0].id, "party.static");
        assert!(infos[0].loaded, "load_error: {}", infos[0].load_error);
        assert!(infos[0].capabilities.contains(&"searchTracks".to_string()));

        let tracks = manager.search_tracks("hello");
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Song hello");
        assert_eq!(tracks[0].duration_sec, 180);

        let track = Track {
            id: "v1".into(),
            title: "hello".into(),
            artist: "Artist".into(),
            ..Default::default()
        };
        let (lyrics, provider) = manager.get_lyrics(&track).expect("lyrics");
        assert!(lyrics.contains("hello hello"), "lyrics: {lyrics}");
        assert_eq!(provider, "Static Test");

        let url = manager.get_track_stream_url(&track);
        assert_eq!(url, "https://example.invalid/v1.m4a");

        let via_trait =
            ArchProvider::track_stream_url(&*manager, &track).expect("trait stream url");
        assert_eq!(via_trait, url);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sha_mismatch_rejects_android_package() {
        let base = std::env::temp_dir().join(format!("moodify-arch-sha-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let modules_dir = base.join("modules");
        write_module(
            &modules_dir.join("badmod"),
            r#"{"format":"moodify.module","entry":"provider.js","sha256":"0000000000000000000000000000000000000000000000000000000000000000","module":{"id":"party.bad","name":"Bad","version":"1"}}"#,
            "module.exports = {};",
        );
        let manager = ArchModuleManager::shared(&modules_dir, test_settings());
        let infos = manager.modules();
        assert_eq!(infos.len(), 1, "infos: {infos:?}");
        assert!(!infos[0].loaded);
        assert!(infos[0].load_error.contains("SHA-256"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn imports_arch_zip_package() {
        let base = std::env::temp_dir().join(format!("moodify-arch-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let modules_dir = base.join("modules");
        std::fs::create_dir_all(&modules_dir).unwrap();
        let js = "module.exports = { getLyrics: function(song) { return 'plain words'; } };";
        let sha = hex_lower(&Sha256::digest(js.as_bytes()));
        let manifest = format!(
            r#"{{"format":"moodify.module","formatVersion":1,"apiVersion":1,"entry":"provider.js","sha256":"{sha}","module":{{"id":"party.zip","name":"Zip Mod","version":"2.0","type":["lyrics_provider"],"capabilities":["getLyrics"]}}}}"#
        );
        let zip = pack_zip_stored(&[
            ("manifest.json", manifest.as_bytes()),
            ("provider.js", js.as_bytes()),
        ]);
        let arch_path = base.join("zipmod.arch");
        std::fs::write(&arch_path, &zip).unwrap();
        let manager = ArchModuleManager::shared(&modules_dir, test_settings());
        manager.import_module_file(&arch_path).expect("import");
        let infos = manager.modules();
        assert_eq!(infos.len(), 1, "infos: {infos:?}");
        assert_eq!(infos[0].id, "party.zip");
        assert!(infos[0].loaded);
        let track = Track {
            title: "T".into(),
            artist: "A".into(),
            ..Default::default()
        };
        let (text, _) = manager.get_lyrics(&track).expect("lyrics via zip module");
        assert_eq!(text, "plain words");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn disabled_module_is_skipped() {
        let base = std::env::temp_dir().join(format!("moodify-arch-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let modules_dir = base.join("modules");
        write_module(
            &modules_dir.join("offmod"),
            r#"{"id":"offmod","name":"Off","version":"1"}"#,
            "module.exports = { searchTracks: function(q) { return [{id:'x',title:'Nope',artist:'A'}]; } };",
        );
        let manager = ArchModuleManager::shared(&modules_dir, test_settings());
        manager.set_module_enabled("offmod", false);
        assert!(manager.search_tracks("q").is_empty());
        manager.set_module_enabled("offmod", true);
        assert_eq!(manager.search_tracks("q").len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn example_lrclib_module_shape_loads_without_network() {
        // The bundled example module must at least parse and register
        // getLyrics (its fetch calls only run when invoked).
        let base = std::env::temp_dir().join(format!("moodify-arch-ex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let modules_dir = base.join("modules");
        let module_dir = modules_dir.join("lrclib");
        let example_js = include_str!("../../../../tools/arch-example/provider.js");
        write_module(
            &module_dir,
            r#"{"format":"moodify.module","formatVersion":1,"apiVersion":1,"entry":"provider.js","module":{"id":"party.lrclib","name":"LRCLIB Lyrics","version":"1.0.0","type":["lyrics_provider"],"capabilities":["getLyrics"]}}"#,
            example_js,
        );
        let manager = ArchModuleManager::shared(&modules_dir, test_settings());
        let infos = manager.modules();
        assert_eq!(infos.len(), 1, "infos: {infos:?}");
        assert!(infos[0].loaded, "load_error: {}", infos[0].load_error);
        assert!(infos[0].capabilities.contains(&"getLyrics".to_string()));
        let _ = std::fs::remove_dir_all(&base);
    }
}
