//! Feature toggle system: DAG dependencies + lifecycle state machine +
//! idle worker reaping. This is the heart of the memory budget: a disabled
//! feature registers no hotkey, installs no hook, spawns no process.

use fusion_proto::{feature, WorkerKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureState {
    Disabled,
    /// Enabled, hotkey registered, worker process NOT started.
    EnabledCold,
    Starting,
    Active,
    IdleGrace {
        since: Instant,
    },
    Stopping,
}

#[derive(Debug, Clone, Copy)]
pub struct FeatureSpec {
    pub id: &'static str,
    pub worker: WorkerKind,
    pub deps: &'static [&'static str],
    pub default_enabled: bool,
    pub default_hotkey: Option<&'static str>,
    pub idle_ttl_secs: u64,
}

/// The full feature catalogue (architecture doc §3.1).
pub const CATALOGUE: &[FeatureSpec] = &[
    spec(feature::CORE_RPC.0, WorkerKind::Core, &[], true, None, 0),
    spec(
        feature::CAPTURE_BASIC.0,
        WorkerKind::Capture,
        &[],
        true,
        Some("Ctrl+Alt+A"),
        30,
    ),
    spec(
        feature::CAPTURE_UI_SNAP.0,
        WorkerKind::Capture,
        &[feature::CAPTURE_BASIC.0],
        true,
        None,
        30,
    ),
    spec(
        feature::CAPTURE_ANNOTATE.0,
        WorkerKind::Capture,
        &[feature::CAPTURE_BASIC.0],
        true,
        None,
        30,
    ),
    spec(
        feature::CAPTURE_SCROLL.0,
        WorkerKind::Media,
        &[feature::CAPTURE_BASIC.0],
        false,
        None,
        30,
    ),
    spec(
        feature::PIN_STATIC.0,
        WorkerKind::Capture,
        &[feature::CAPTURE_BASIC.0],
        true,
        Some("Ctrl+Alt+T"),
        30,
    ),
    spec(
        feature::PIN_LIVE_WINDOW.0,
        WorkerKind::Capture,
        &[feature::PIN_STATIC.0],
        false,
        None,
        30,
    ),
    spec(
        feature::PIN_OCR_SELECT.0,
        WorkerKind::Ocr,
        &[feature::PIN_STATIC.0, feature::OCR_LOCAL.0],
        true,
        None,
        90,
    ),
    spec(feature::OCR_LOCAL.0, WorkerKind::Ocr, &[], true, None, 90),
    spec(
        feature::OCR_QRCODE.0,
        WorkerKind::Ocr,
        &[feature::CAPTURE_BASIC.0],
        false,
        None,
        90,
    ),
    spec(
        feature::PRIVACY_AUTO_MOSAIC.0,
        WorkerKind::Ocr,
        &[
            feature::CAPTURE_ANNOTATE.0,
            feature::OCR_LOCAL.0,
            feature::PIN_STATIC.0,
        ],
        false,
        None,
        90,
    ),
    spec(
        feature::PRIVACY_INPAINT.0,
        WorkerKind::Ocr,
        &[feature::CAPTURE_ANNOTATE.0],
        false,
        None,
        90,
    ),
    spec(
        feature::RECORD_SCREEN.0,
        WorkerKind::Media,
        &[feature::CAPTURE_BASIC.0],
        false,
        None,
        30,
    ),
    spec(
        feature::TRANSLATE_SELECTION.0,
        WorkerKind::Plugin,
        &[],
        true,
        Some("Alt+D"),
        45,
    ),
    spec(
        feature::TRANSLATE_CLIPBOARD.0,
        WorkerKind::Core,
        &[feature::TRANSLATE_SELECTION.0],
        false,
        None,
        0,
    ),
    spec(
        feature::TRANSLATE_SCREENSHOT.0,
        WorkerKind::Plugin,
        &[
            feature::CAPTURE_BASIC.0,
            feature::TRANSLATE_SELECTION.0,
            feature::OCR_LOCAL.0,
        ],
        true,
        Some("Alt+S"),
        45,
    ),
    spec(
        feature::TRANSLATE_TTS.0,
        WorkerKind::Plugin,
        &[feature::TRANSLATE_SELECTION.0],
        false,
        None,
        45,
    ),
    spec(
        feature::TRANSLATE_VOCAB.0,
        WorkerKind::Plugin,
        &[feature::TRANSLATE_SELECTION.0],
        false,
        None,
        45,
    ),
    spec(
        feature::PLUGIN_POTEXT.0,
        WorkerKind::Plugin,
        &[],
        true,
        None,
        45,
    ),
];

const fn spec(
    id: &'static str,
    worker: WorkerKind,
    deps: &'static [&'static str],
    default_enabled: bool,
    default_hotkey: Option<&'static str>,
    idle_ttl_secs: u64,
) -> FeatureSpec {
    FeatureSpec {
        id,
        worker,
        deps,
        default_enabled,
        default_hotkey,
        idle_ttl_secs,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeaturesFile {
    pub schema_version: u32,
    #[serde(default = "default_preset")]
    pub active_preset: String,
    /// "strict" | "balanced" | "warm"
    #[serde(default = "default_profile")]
    pub memory_profile: String,
    #[serde(default = "default_ui_ttl")]
    pub ui_keep_alive_secs: u64,
    #[serde(default = "default_ocr_ttl")]
    pub ocr_idle_unload_secs: u64,
    #[serde(default = "default_media_ttl")]
    pub media_idle_unload_secs: u64,
    pub features: HashMap<String, FeatureConfig>,
    #[serde(default = "default_theme")]
    pub theme_id: String,
}
fn default_theme() -> String {
    "default-dark".into()
}
fn default_preset() -> String {
    "full".into()
}
fn default_profile() -> String {
    "balanced".into()
}
fn default_ui_ttl() -> u64 {
    45
}
fn default_ocr_ttl() -> u64 {
    90
}
fn default_media_ttl() -> u64 {
    30
}

impl Default for FeaturesFile {
    fn default() -> Self {
        let features = CATALOGUE
            .iter()
            .map(|s| {
                (
                    s.id.to_string(),
                    FeatureConfig {
                        enabled: s.default_enabled,
                        hotkey: s.default_hotkey.map(|h| h.to_string()),
                        installed: false,
                    },
                )
            })
            .collect();
        Self {
            schema_version: 1,
            active_preset: default_preset(),
            memory_profile: default_profile(),
            ui_keep_alive_secs: default_ui_ttl(),
            ocr_idle_unload_secs: default_ocr_ttl(),
            media_idle_unload_secs: default_media_ttl(),
            features,
            theme_id: default_theme(),
        }
    }
}

impl FeaturesFile {
    pub fn load(path: &std::path::Path) -> std::io::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg: Self = serde_json::from_str(&text)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                if cfg.schema_version != 1 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Unsupported settings schema",
                    ));
                }
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }
}

#[derive(Clone)]
pub struct FeatureEntry {
    pub spec: &'static FeatureSpec,
    pub state: FeatureState,
    pub active_jobs: HashSet<u64>,
    /// Placeholder lock, e.g. open pins keep the capture worker alive.
    pub pin_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureError {
    Unknown(String),
    Disabled(String),
    MissingDependency { feature: String, dependency: String },
}

impl std::fmt::Display for FeatureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeatureError::Unknown(id) => write!(f, "unknown feature: {id}"),
            FeatureError::Disabled(id) => write!(f, "feature {id} is disabled by user"),
            FeatureError::MissingDependency {
                feature,
                dependency,
            } => {
                write!(f, "feature {feature} requires {dependency}")
            }
        }
    }
}
impl std::error::Error for FeatureError {}

pub struct FeatureManager {
    pub entries: HashMap<&'static str, FeatureEntry>,
    pub worker_children: Vec<(WorkerKind, std::process::Child)>,
}

impl FeatureManager {
    pub fn from_config(cfg: &FeaturesFile) -> Self {
        let entries = CATALOGUE
            .iter()
            .map(|s| {
                let enabled = cfg
                    .features
                    .get(s.id)
                    .map(|c| c.enabled)
                    .unwrap_or(s.default_enabled);
                (
                    s.id,
                    FeatureEntry {
                        spec: s,
                        state: if enabled {
                            FeatureState::EnabledCold
                        } else {
                            FeatureState::Disabled
                        },
                        active_jobs: HashSet::new(),
                        pin_count: 0,
                    },
                )
            })
            .collect();
        let mut manager = Self {
            entries,
            worker_children: Vec::new(),
        };
        for s in CATALOGUE {
            if manager.state(s.id) == Some(FeatureState::Disabled) {
                let _ = manager.disable(s.id);
            }
        }
        manager
    }

    pub fn preset(&mut self, id: &str) -> Result<Vec<&'static str>, FeatureError> {
        let wanted: &[&str] = match id {
            "minimal" => &["translate.selection"],
            "capture" => &[
                "capture.basic",
                "capture.annotate",
                "capture.ui_snap",
                "pin.static",
            ],
            "full" => &[
                "translate.clipboard",
                "privacy.inpaint",
                "capture.scroll",
                "capture.annotate",
                "capture.ui_snap",
                "pin.live_window",
                "pin.ocr_select",
                "privacy.auto_mosaic",
                "ocr.qrcode",
                "record.screen",
                "translate.screenshot",
                "translate.tts",
                "translate.vocab",
                "plugin.potext",
            ],
            _ => return Err(FeatureError::Unknown(id.to_owned())),
        };
        let mut target = FeatureManager::from_config(&FeaturesFile::default());
        for spec in CATALOGUE {
            if spec.id != "core.rpc" {
                target.disable(spec.id)?;
            }
        }
        for item in wanted {
            target.enable(item)?;
        }
        let mut disabled = Vec::new();
        for spec in CATALOGUE {
            if target.state(spec.id) == Some(FeatureState::Disabled) {
                disabled.extend(self.disable(spec.id)?);
            } else {
                self.enable(spec.id)?;
            }
        }
        Ok(disabled)
    }

    /// Reap exited worker children; returns how many were removed.
    /// Fresh-capture depends on this: a dead capture worker must never
    /// block the next capture.
    pub fn reap_dead_workers(&mut self) -> usize {
        let before = self.worker_children.len();
        self.worker_children
            .retain_mut(|(_, child)| matches!(child.try_wait(), Ok(None)));
        before - self.worker_children.len()
    }
    pub fn track_worker(&mut self, kind: WorkerKind, child: std::process::Child) {
        self.reap_dead_workers();
        self.worker_children.push((kind, child));
    }
    pub fn kill_all_workers(&mut self) {
        for (_, child) in self.worker_children.iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.worker_children.clear();
    }
    pub fn state(&self, id: &str) -> Option<FeatureState> {
        self.entries.get(id).map(|e| e.state)
    }

    /// Enable a feature and (transitively) everything it depends on.
    pub fn enable(&mut self, id: &str) -> Result<(), FeatureError> {
        let spec = self.spec(id)?;
        for dep in spec.deps {
            self.enable(dep)?;
        }
        let e = self.entries.get_mut(id).unwrap();
        if e.state == FeatureState::Disabled {
            e.state = FeatureState::EnabledCold;
        }
        Ok(())
    }

    /// Disable a feature and everything that (transitively) depends on it.
    /// Returns the ids that were turned off, for hotkey/hook teardown.
    pub fn disable(&mut self, id: &str) -> Result<Vec<&'static str>, FeatureError> {
        self.spec(id)?;
        let mut turned_off = Vec::new();
        let dependents: Vec<&'static str> = CATALOGUE
            .iter()
            .filter(|s| s.id != id && s.deps.contains(&id))
            .map(|s| s.id)
            .collect();
        for dep in dependents {
            turned_off.extend(self.disable(dep)?);
        }
        let e = self.entries.get_mut(id).unwrap();
        if e.state != FeatureState::Disabled {
            e.state = FeatureState::Disabled;
            e.active_jobs.clear();
            turned_off.push(e.spec.id);
        }
        Ok(turned_off)
    }

    fn spec(&self, id: &str) -> Result<&'static FeatureSpec, FeatureError> {
        CATALOGUE
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| FeatureError::Unknown(id.to_string()))
    }

    /// Which worker must be running for this feature, validating that the
    /// feature and its dependencies are enabled. The caller spawns the
    /// worker (same exe, `--role=...`) if `worker_pids` has no entry.
    pub fn ensure_ready(&mut self, id: &str) -> Result<WorkerKind, FeatureError> {
        let spec = self.spec(id)?;
        match self.state(id) {
            Some(FeatureState::Disabled) | None => {
                return Err(FeatureError::Disabled(id.to_string()))
            }
            _ => {}
        }
        for dep in spec.deps {
            if self.state(dep) == Some(FeatureState::Disabled) {
                return Err(FeatureError::MissingDependency {
                    feature: id.to_string(),
                    dependency: dep.to_string(),
                });
            }
        }
        Ok(spec.worker)
    }

    pub fn job_started(&mut self, id: &str, req_id: u64) {
        if let Some(e) = self.entries.get_mut(id) {
            if e.state == FeatureState::Disabled {
                return;
            }
            e.active_jobs.insert(req_id);
            e.state = FeatureState::Active;
        }
    }

    pub fn job_finished(&mut self, id: &str, req_id: u64, now: Instant) {
        if let Some(e) = self.entries.get_mut(id) {
            e.active_jobs.remove(&req_id);
            if e.active_jobs.is_empty() && e.state == FeatureState::Active {
                e.state = FeatureState::IdleGrace { since: now };
            }
        }
    }

    /// Workers whose every feature is cold or past its idle TTL, with no
    /// active jobs and no pins holding them open. The caller sends a
    /// graceful Shutdown, waits 500 ms, then force-kills: process exit is
    /// the only reliable way to return 100% of physical pages to the OS.
    pub fn reapable_workers(&self, now: Instant) -> Vec<WorkerKind> {
        let mut out = Vec::new();
        // Consider every worker kind that has features, not only those
        // with a currently tracked child (state machine is the source
        // of truth; child ownership is tracked separately).
        let mut kinds: Vec<WorkerKind> = Vec::new();
        for (w, _) in &self.worker_children {
            if !kinds.contains(w) {
                kinds.push(*w);
            }
        }
        for worker in &kinds {
            if *worker == WorkerKind::Core {
                continue; // resident kernel never reaps itself
            }
            let related: Vec<&FeatureEntry> = self
                .entries
                .values()
                .filter(|e| e.spec.worker == *worker && e.state != FeatureState::Disabled)
                .collect();
            if related.is_empty() {
                let pinned = self
                    .entries
                    .values()
                    .any(|e| e.spec.worker == *worker && e.pin_count > 0);
                if !pinned {
                    out.push(*worker);
                }
                continue;
            }
            let busy = related
                .iter()
                .any(|e| !e.active_jobs.is_empty() || e.pin_count > 0);
            if busy {
                continue;
            }
            let all_expired = related.iter().all(|e| match e.state {
                FeatureState::EnabledCold => true,
                FeatureState::IdleGrace { since } => {
                    now.duration_since(since) >= Duration::from_secs(e.spec.idle_ttl_secs)
                }
                _ => false,
            });
            if all_expired {
                out.push(*worker);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> FeatureManager {
        FeatureManager::from_config(&FeaturesFile::default())
    }

    #[test]
    fn catalogue_is_acyclic_and_deps_exist() {
        for s in CATALOGUE {
            for dep in s.deps {
                assert!(CATALOGUE.iter().any(|c| c.id == *dep), "{} -> {dep}", s.id);
            }
        }
        // DFS cycle check
        fn visit<'a>(id: &'a str, stack: &mut Vec<&'a str>) {
            assert!(!stack.contains(&id), "cycle at {id}");
            stack.push(id);
            if let Some(s) = CATALOGUE.iter().find(|c| c.id == id) {
                for dep in s.deps {
                    visit(dep, stack);
                }
            }
            stack.pop();
        }
        for s in CATALOGUE {
            visit(s.id, &mut Vec::new());
        }
    }

    #[test]
    fn enable_pulls_in_dependencies() {
        let mut m = manager();
        m.disable(feature::PIN_OCR_SELECT.0).unwrap();
        assert_eq!(
            m.state(feature::PIN_OCR_SELECT.0),
            Some(FeatureState::Disabled)
        );
        m.enable(feature::PIN_OCR_SELECT.0).unwrap();
        assert_eq!(
            m.state(feature::OCR_LOCAL.0),
            Some(FeatureState::EnabledCold)
        );
        assert_eq!(
            m.state(feature::PIN_STATIC.0),
            Some(FeatureState::EnabledCold)
        );
    }

    #[test]
    fn disable_cascades_to_dependents() {
        let mut m = manager();
        m.enable(feature::PIN_OCR_SELECT.0).unwrap();
        let off = m.disable(feature::OCR_LOCAL.0).unwrap();
        assert!(off.contains(&feature::OCR_LOCAL.0));
        assert!(off.contains(&feature::PIN_OCR_SELECT.0));
        assert_eq!(
            m.state(feature::PIN_OCR_SELECT.0),
            Some(FeatureState::Disabled)
        );
    }

    #[test]
    fn presets_reconcile_windows_tools() {
        let mut m = FeatureManager::from_config(&FeaturesFile::default());
        m.preset("full").unwrap();
        for s in CATALOGUE {
            assert!(m.ensure_ready(s.id).is_ok(), "{}", s.id);
        }
        m.disable("ocr.local").unwrap();
        assert!(m.ensure_ready("translate.screenshot").is_err());
        m.preset("minimal").unwrap();
        for id in ["privacy.inpaint", "translate.clipboard", "capture.basic"] {
            assert!(m.ensure_ready(id).is_err());
        }
    }

    #[test]
    fn disabled_feature_refuses_work() {
        let mut m = manager();
        assert!(matches!(
            m.ensure_ready(feature::RECORD_SCREEN.0),
            Err(FeatureError::Disabled(_))
        ));
        assert_eq!(
            m.ensure_ready(feature::CAPTURE_BASIC.0).unwrap(),
            WorkerKind::Capture
        );
    }

    #[test]
    fn idle_worker_reaped_only_after_ttl_and_never_with_pins() {
        let mut m = manager();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        m.track_worker(WorkerKind::Capture, child);
        let t0 = Instant::now();
        m.job_started(feature::CAPTURE_BASIC.0, 1);
        assert!(m.reapable_workers(t0).is_empty());
        m.job_finished(feature::CAPTURE_BASIC.0, 1, t0);
        // Other capture features are still EnabledCold; basic is in grace.
        assert!(m.reapable_workers(t0 + Duration::from_secs(10)).is_empty());
        assert_eq!(
            m.reapable_workers(t0 + Duration::from_secs(31)),
            vec![WorkerKind::Capture]
        );
        // An open pin holds the worker open past TTL.
        m.entries.get_mut(feature::PIN_STATIC.0).unwrap().pin_count = 1;
        assert!(m
            .reapable_workers(t0 + Duration::from_secs(3600))
            .is_empty());
        m.kill_all_workers();
    }

    #[test]
    fn switching_presets_keeps_dependencies_consistent() {
        let mut m = manager();
        for preset in ["minimal", "full", "capture", "minimal"] {
            m.preset(preset).unwrap();
            for s in CATALOGUE {
                if m.state(s.id) != Some(FeatureState::Disabled) {
                    assert!(m.ensure_ready(s.id).is_ok())
                }
            }
        }
        assert!(m.ensure_ready("capture.basic").is_err());
        assert!(m.ensure_ready("translate.selection").is_ok());
        assert!(m.preset("invalid").is_err());
    }

    #[test]
    fn features_file_round_trip() {
        let cfg = FeaturesFile::default();
        let text = serde_json::to_string(&cfg).unwrap();
        let back: FeaturesFile = serde_json::from_str(&text).unwrap();
        assert_eq!(back.features.len(), CATALOGUE.len());
        assert!(back.features[feature::CAPTURE_BASIC.0].enabled);
        assert!(!back.features[feature::RECORD_SCREEN.0].enabled);
    }
}
