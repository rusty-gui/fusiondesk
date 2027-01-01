//! Selection capture ("划词取词"): hotkey -> simulated Ctrl+C -> read
//! clipboard -> restore clipboard.
//!
//! The platform-independent algorithm lives here against a
//! [`ClipboardBackend`] trait so it is fully unit-testable; the Windows
//! implementation is in `windows_selection.rs`.
//!
//! Safety rules (reimplemented):
//! - back up ALL clipboard formats before touching anything, restore after;
//! - wait for hotkey modifiers to be released first, otherwise the
//!   simulated Ctrl+C merges with the still-held Alt/Shift and misfires;
//! - poll the clipboard sequence number (≤250 ms) instead of sleeping a
//!   fixed delay — fast apps answer in ~15 ms, slow ones get their chance;
//! - a self-trigger guard flag prevents the clipboard listener from
//!   treating our own simulated copy as a user copy (feedback loop);
//! - foreground apps on the blacklist (IDEs/terminals where Ctrl+C means
//!   interrupt) are skipped or not restored, per config.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct SelectionConfig {
    /// Total budget waiting for the clipboard to change.
    pub poll_budget: Duration,
    pub poll_interval: Duration,
    /// Budget waiting for modifiers to be released.
    pub modifier_budget: Duration,
    /// Process names (lowercase, e.g. "code.exe") where simulated copy
    /// must not run at all.
    pub blacklist: Vec<String>,
    /// Process names where we copy but do not restore the clipboard
    /// (restoring confuses some terminals/IDEs).
    pub no_restore: Vec<String>,
    pub restore_clipboard: bool,
}

impl Default for SelectionConfig {
    fn default() -> Self {
        Self {
            poll_budget: Duration::from_millis(1200),
            poll_interval: Duration::from_millis(15),
            modifier_budget: Duration::from_millis(500),
            blacklist: vec![
                "windowsterminal.exe".into(),
                "conhost.exe".into(),
                "cmd.exe".into(),
                "powershell.exe".into(),
                "pwsh.exe".into(),
            ],
            no_restore: vec!["code.exe".into(), "idea64.exe".into()],
            restore_clipboard: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionError {
    /// Foreground app is blacklisted; nothing was touched.
    Blacklisted(String),
    /// Modifiers still held after the budget; simulated copy would misfire.
    ModifiersHeld,
    /// Clipboard never changed (nothing selected, or app ignored Ctrl+C).
    NoSelection,
    CopyDeclined,
    Backend(String),
}

impl std::fmt::Display for SelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SelectionError::Blacklisted(app) => write!(f, "selection skipped in {app} (blacklist)"),
            SelectionError::ModifiersHeld => write!(f, "hotkey modifiers still held"),
            SelectionError::NoSelection => write!(f, "no selection captured"),
            SelectionError::CopyDeclined => write!(f, "Selection cancelled"),
            SelectionError::Backend(e) => write!(f, "clipboard backend: {e}"),
        }
    }
}

/// Opaque multi-format clipboard snapshot.
#[derive(Debug, Clone, Default)]
pub struct ClipboardSnapshot {
    /// (format id, raw bytes) pairs.
    pub formats: Vec<(u32, Vec<u8>)>,
}

pub trait ClipboardBackend {
    fn approve_unrestored_copy(&self) -> bool {
        false
    }
    /// Prefer direct text ranges so complex clipboards stay untouched.
    fn selected_text(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn sequence_number(&self) -> u32;
    fn snapshot(&self) -> Result<ClipboardSnapshot, String>;
    fn restore(&self, snapshot: &ClipboardSnapshot, expected: u32) -> Result<(), String>;
    fn read_text(&self) -> Result<Option<String>, String>;
    fn atomic_selection(
        &self,
        _snapshot: &ClipboardSnapshot,
        _seq: u32,
        _owner: usize,
    ) -> Option<Result<Option<String>, String>> {
        None
    }
    fn owner(&self) -> usize {
        0
    }
    fn read_copy(&self, seq: u32, _owner: usize) -> Result<(Option<String>, u32), String> {
        self.read_text().map(|t| (t, seq))
    }
    fn send_copy(&self) -> Result<(), String>;
    fn modifiers_down(&self) -> bool;
    fn foreground_app(&self) -> String;
}

/// Guard consulted by the clipboard listener: while a selection capture
/// is in flight, clipboard-change events are ours and must be ignored.
#[derive(Debug, Default)]
pub struct SelfTriggerGuard(AtomicBool);

impl SelfTriggerGuard {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_self_triggered(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    fn set(&self, v: bool) {
        self.0.store(v, Ordering::SeqCst);
    }
}

struct GuardScope<'a>(&'a SelfTriggerGuard);
impl Drop for GuardScope<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Capture the current selection as text.
pub fn capture_selection<B: ClipboardBackend>(
    backend: &B,
    config: &SelectionConfig,
    guard: &SelfTriggerGuard,
) -> Result<String, SelectionError> {
    let app = backend.foreground_app().to_ascii_lowercase();
    if config
        .blacklist
        .iter()
        .any(|b| b.eq_ignore_ascii_case(&app))
    {
        return Err(SelectionError::Blacklisted(app));
    }

    // Wait for the user to let go of Alt/Ctrl/Shift from the hotkey.
    let deadline = Instant::now() + config.modifier_budget;
    while backend.modifiers_down() {
        if Instant::now() >= deadline {
            return Err(SelectionError::ModifiersHeld);
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    if let Some(text) = backend.selected_text().map_err(SelectionError::Backend)? {
        if backend.foreground_app().to_ascii_lowercase() != app {
            return Err(SelectionError::Backend(
                "Application changed during selection".into(),
            ));
        }
        return Ok(text);
    }
    let before_snapshot = backend.sequence_number();
    let snapshot = match backend.snapshot() {
        Ok(saved) => Some(saved),
        Err(_)
            if backend.sequence_number() == before_snapshot
                && backend.foreground_app().eq_ignore_ascii_case(&app)
                && backend.approve_unrestored_copy() =>
        {
            None
        }
        Err(_) => return Err(SelectionError::CopyDeclined),
    };
    let seq_before = backend.sequence_number();

    if seq_before != before_snapshot || backend.foreground_app().to_ascii_lowercase() != app {
        return Err(SelectionError::Backend(
            "Clipboard or active application changed".into(),
        ));
    }
    guard.set(true);
    let _scope = GuardScope(guard);

    let skip_restore = !config.restore_clipboard
        || config
            .no_restore
            .iter()
            .any(|b| b.eq_ignore_ascii_case(&app));
    let mut observed = None;
    let result = (|| {
        backend.send_copy().map_err(SelectionError::Backend)?;
        let deadline = Instant::now() + config.poll_budget;
        loop {
            let seq = backend.sequence_number();
            if seq != seq_before {
                let owner = backend.owner();
                observed = Some(seq);
                // Wait for the publishing app to finish its burst of writes.
                std::thread::sleep(Duration::from_millis(45));
                if let Some(saved) = snapshot.as_ref().filter(|_| !skip_restore) {
                    if let Some(result) = backend.atomic_selection(saved, seq, owner) {
                        observed = None;
                        return result
                            .map_err(SelectionError::Backend)?
                            .filter(|s| !s.trim().is_empty())
                            .ok_or(SelectionError::NoSelection);
                    }
                }
                let (text, stable) = backend
                    .read_copy(seq, owner)
                    .map_err(SelectionError::Backend)?;
                observed = Some(stable);
                return match text {
                    Some(text) if !text.trim().is_empty() => Ok(text),
                    _ => Err(SelectionError::NoSelection),
                };
            }
            if Instant::now() >= deadline {
                return Err(SelectionError::NoSelection);
            }
            std::thread::sleep(config.poll_interval);
        }
    })();

    // Restore even on failure: the user's clipboard is sacred.
    if observed.is_some_and(|seq| seq != backend.sequence_number()) {
        return Err(SelectionError::Backend(
            "clipboard changed during copy".into(),
        ));
    }
    if let (Some(seq), Some(snapshot)) = (observed.filter(|_| !skip_restore), snapshot) {
        backend
            .restore(&snapshot, seq)
            .map_err(SelectionError::Backend)?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        seq: RefCell<u32>,
        text: RefCell<Option<String>>,
        snapshot_text: RefCell<Option<String>>,
        modifiers: RefCell<bool>,
        app: String,
        copy_sets_text: Option<String>,
        restored: RefCell<bool>,
        copy_sent: RefCell<bool>,
    }

    impl Fake {
        fn new(app: &str) -> Self {
            Self {
                seq: RefCell::new(1),
                text: RefCell::new(Some("old clipboard".into())),
                snapshot_text: RefCell::new(None),
                modifiers: RefCell::new(false),
                app: app.into(),
                copy_sets_text: Some("selected words".into()),
                restored: RefCell::new(false),
                copy_sent: RefCell::new(false),
            }
        }
    }

    impl ClipboardBackend for Fake {
        fn approve_unrestored_copy(&self) -> bool {
            self.app == "unsupported-approved"
        }
        fn selected_text(&self) -> Result<Option<String>, String> {
            Ok((self.app == "direct").then(|| "selected text".to_owned()))
        }
        fn sequence_number(&self) -> u32 {
            *self.seq.borrow()
        }
        fn snapshot(&self) -> Result<ClipboardSnapshot, String> {
            if self.app.starts_with("unsupported") {
                return Err("cannot serialize".into());
            }
            *self.snapshot_text.borrow_mut() = self.text.borrow().clone();
            Ok(ClipboardSnapshot {
                formats: vec![(13, b"old".to_vec())],
            })
        }
        fn restore(&self, _s: &ClipboardSnapshot, _expected: u32) -> Result<(), String> {
            *self.text.borrow_mut() = self.snapshot_text.borrow().clone();
            *self.restored.borrow_mut() = true;
            Ok(())
        }
        fn read_copy(&self, seq: u32, _owner: usize) -> Result<(Option<String>, u32), String> {
            if self.app == "delayed" || self.app == "newcopy" {
                *self.seq.borrow_mut() += 1;
            }
            Ok((
                self.read_text()?,
                if self.app == "delayed" {
                    self.sequence_number()
                } else {
                    seq
                },
            ))
        }
        fn read_text(&self) -> Result<Option<String>, String> {
            Ok(self.text.borrow().clone())
        }
        fn send_copy(&self) -> Result<(), String> {
            *self.copy_sent.borrow_mut() = true;
            if let Some(t) = &self.copy_sets_text {
                *self.text.borrow_mut() = Some(t.clone());
                *self.seq.borrow_mut() += 1;
            }
            Ok(())
        }
        fn modifiers_down(&self) -> bool {
            *self.modifiers.borrow()
        }
        fn foreground_app(&self) -> String {
            self.app.clone()
        }
    }

    #[test]
    fn unsupported_clipboard_needs_explicit_consent() {
        let fake = Fake::new("unsupported");
        assert!(matches!(
            capture_selection(&fake, &SelectionConfig::default(), &SelfTriggerGuard::new()),
            Err(SelectionError::CopyDeclined)
        ));
        assert!(!*fake.copy_sent.borrow());
        let approved = Fake::new("unsupported-approved");
        assert_eq!(
            capture_selection(
                &approved,
                &SelectionConfig::default(),
                &SelfTriggerGuard::new()
            )
            .unwrap(),
            "selected words"
        );
        assert!(!*approved.restored.borrow());
    }

    #[test]
    fn delayed_publication_restores_but_independent_copy_wins() {
        for app in ["delayed", "newcopy"] {
            let fake = Fake::new(app);
            let result =
                capture_selection(&fake, &SelectionConfig::default(), &SelfTriggerGuard::new());
            assert_eq!(result.is_ok(), app == "delayed");
            assert_eq!(*fake.restored.borrow(), app == "delayed");
        }
    }
    #[test]
    fn text_range_leaves_clipboard_untouched() {
        let fake = Fake::new("direct");
        assert_eq!(
            capture_selection(&fake, &SelectionConfig::default(), &SelfTriggerGuard::new())
                .unwrap(),
            "selected text"
        );
        assert!(fake.snapshot_text.borrow().is_none());
        assert!(!*fake.copy_sent.borrow());
    }

    #[test]
    fn happy_path_restores_clipboard_and_clears_guard() {
        let fake = Fake::new("chrome.exe");
        let guard = SelfTriggerGuard::new();
        let text = capture_selection(&fake, &SelectionConfig::default(), &guard).unwrap();
        assert_eq!(text, "selected words");
        assert!(*fake.restored.borrow());
        assert_eq!(fake.text.borrow().as_deref(), Some("old clipboard"));
        assert!(!guard.is_self_triggered());
    }

    #[test]
    fn blacklist_touches_nothing() {
        let fake = Fake::new("WindowsTerminal.exe");
        let err = capture_selection(&fake, &SelectionConfig::default(), &SelfTriggerGuard::new())
            .unwrap_err();
        assert!(matches!(err, SelectionError::Blacklisted(_)));
        assert!(!*fake.copy_sent.borrow());
    }

    #[test]
    fn no_selection_leaves_unchanged_clipboard_alone() {
        let mut fake = Fake::new("notepad.exe");
        fake.copy_sets_text = None;
        let mut config = SelectionConfig::default();
        config.poll_budget = Duration::from_millis(60);
        config.poll_interval = Duration::from_millis(10);
        let err = capture_selection(&fake, &config, &SelfTriggerGuard::new()).unwrap_err();
        assert_eq!(err, SelectionError::NoSelection);
        assert!(!*fake.restored.borrow());
    }

    #[test]
    fn modifiers_held_aborts_before_copy() {
        let fake = Fake::new("chrome.exe");
        *fake.modifiers.borrow_mut() = true;
        let mut config = SelectionConfig::default();
        config.modifier_budget = Duration::from_millis(50);
        let err = capture_selection(&fake, &config, &SelfTriggerGuard::new()).unwrap_err();
        assert_eq!(err, SelectionError::ModifiersHeld);
        assert!(!*fake.copy_sent.borrow());
    }

    #[test]
    fn no_restore_list_respected() {
        let fake = Fake::new("Code.exe");
        let text = capture_selection(&fake, &SelectionConfig::default(), &SelfTriggerGuard::new())
            .unwrap();
        assert_eq!(text, "selected words");
        assert!(!*fake.restored.borrow());
    }
}
