//! Profile-local shortcut store and conflict validator.
//!
//! Manages `<profile>/naru/shortcuts.json` with conflict detection against
//! built-in reserved system chords, other commands, and active extensions.
//! Guarantees zero unwrap in production and atomic file persistence.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        alt: false,
        shift: false,
    };
    pub const ALT: Self = Self {
        ctrl: false,
        alt: true,
        shift: false,
    };
    pub const SHIFT: Self = Self {
        ctrl: false,
        alt: false,
        shift: true,
    };
    pub const CTRL_SHIFT: Self = Self {
        ctrl: true,
        alt: false,
        shift: true,
    };
    pub const ALT_SHIFT: Self = Self {
        ctrl: false,
        alt: true,
        shift: true,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyChord {
    pub modifiers: Modifiers,
    /// Normalized physical or virtual key code (e.g., "KeyT", "KeyL", "F3", "F4", "Escape", "ArrowLeft").
    pub code: String,
}

impl KeyChord {
    pub fn new(modifiers: Modifiers, code: impl Into<String>) -> Self {
        Self {
            modifiers,
            code: code.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutCommand {
    NewTab,
    CloseTab,
    RestoreClosedTab,    // Default: Ctrl+Shift+T
    FocusAddressBar,     // Default: Ctrl+L
    ReloadPage,          // Default: Ctrl+R
    NavigateBack,        // Default: Alt+ArrowLeft
    NavigateForward,     // Default: Alt+ArrowRight
    FindInPage,          // Default: Ctrl+F
    FindNext,            // Default: F3
    FindPrevious,        // Default: Shift+F3
    DismissOverlay,      // Default: Escape
    ToggleSidePanel,     // Default: Alt+Shift+Y
    OpenDeviceSearch,    // Default: Alt+Shift+F
    OpenMiniPopup,       // Custom (Default: None)
    SwitchPreviousTab,   // Custom (Default: None)
    SwitchSplitPane,     // Custom (Default: None)
    OpenInPrivateWindow, // Default: Ctrl+Shift+N
}

impl ShortcutCommand {
    pub const ALL: &'static [Self] = &[
        Self::NewTab,
        Self::CloseTab,
        Self::RestoreClosedTab,
        Self::FocusAddressBar,
        Self::ReloadPage,
        Self::NavigateBack,
        Self::NavigateForward,
        Self::FindInPage,
        Self::FindNext,
        Self::FindPrevious,
        Self::DismissOverlay,
        Self::ToggleSidePanel,
        Self::OpenDeviceSearch,
        Self::OpenMiniPopup,
        Self::SwitchPreviousTab,
        Self::SwitchSplitPane,
        Self::OpenInPrivateWindow,
    ];
}

#[derive(Debug, PartialEq, Eq)]
pub enum ShortcutError {
    /// Alt+F4, Win+*, Ctrl+Alt+Del, single plain printable characters without Ctrl/Alt.
    ReservedSystemChord(KeyChord),
    /// Already bound to another browser command.
    ConflictWithCommand {
        existing: ShortcutCommand,
        chord: KeyChord,
    },
    /// Already bound to an active extension command.
    ConflictWithExtension {
        extension_id: String,
        command_name: String,
        chord: KeyChord,
    },
    CorruptStorePreserved(String),
    GlobalHotkeyUnavailable,
    Io(String),
}

impl std::fmt::Display for ShortcutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GlobalHotkeyUnavailable => write!(f, "Windows에서 이 전역 단축키를 등록할 수 없습니다."),
            Self::ReservedSystemChord(chord) => {
                write!(f, "예약된 시스템 단축키는 재정의할 수 없습니다: {chord:?}")
            }
            Self::ConflictWithCommand { existing, chord } => {
                write!(
                    f,
                    "단축키 {chord:?}는 이미 {existing:?} 명령에 할당되어 있습니다."
                )
            }
            Self::ConflictWithExtension {
                extension_id,
                command_name,
                chord,
            } => {
                write!(
                    f,
                    "단축키 {chord:?}는 확장({extension_id} - {command_name})에 이미 할당되어 있습니다."
                )
            }
            Self::CorruptStorePreserved(err) => {
                write!(f, "손상된 단축키 파일이 보존되었습니다: {err}")
            }
            Self::Io(err) => write!(f, "단축키 입출력 오류: {err}"),
        }
    }
}

impl std::error::Error for ShortcutError {}

/// Checks whether a chord is an OS/system reserved chord that cannot be reassigned.
pub fn is_reserved_system_chord(chord: &KeyChord) -> bool {
    let code_upper = chord.code.to_ascii_uppercase();

    // 1. Alt+F4 (System window close)
    if chord.modifiers.alt && !chord.modifiers.ctrl && code_upper == "F4" {
        return true;
    }

    // 2. Ctrl+Alt+Del
    if chord.modifiers.ctrl
        && chord.modifiers.alt
        && (code_upper == "DELETE" || code_upper == "DEL")
    {
        return true;
    }

    // 3. Plain printable character or digit without Ctrl or Alt (interferes with normal text input)
    let is_functional_or_nav = code_upper.starts_with('F') && code_upper.len() <= 3
        || matches!(
            code_upper.as_str(),
            "ESCAPE"
                | "ESC"
                | "TAB"
                | "ARROWLEFT"
                | "ARROWRIGHT"
                | "ARROWUP"
                | "ARROWDOWN"
                | "HOME"
                | "END"
                | "PAGEUP"
                | "PAGEDOWN"
                | "BACKSPACE"
                | "ENTER"
        );

    if !chord.modifiers.ctrl && !chord.modifiers.alt && !is_functional_or_nav {
        // Plain key (e.g. "KeyA", "Digit1", or Shift+A) cannot be a global shortcut
        return true;
    }

    false
}

/// Returns default bindings for all ShortcutCommand variants.
pub fn default_bindings() -> BTreeMap<ShortcutCommand, Option<KeyChord>> {
    let mut map = BTreeMap::new();
    map.insert(
        ShortcutCommand::NewTab,
        Some(KeyChord::new(Modifiers::CTRL, "KeyT")),
    );
    map.insert(
        ShortcutCommand::CloseTab,
        Some(KeyChord::new(Modifiers::CTRL, "KeyW")),
    );
    map.insert(
        ShortcutCommand::RestoreClosedTab,
        Some(KeyChord::new(Modifiers::CTRL_SHIFT, "KeyT")),
    );
    map.insert(
        ShortcutCommand::FocusAddressBar,
        Some(KeyChord::new(Modifiers::CTRL, "KeyL")),
    );
    map.insert(
        ShortcutCommand::ReloadPage,
        Some(KeyChord::new(Modifiers::CTRL, "KeyR")),
    );
    map.insert(
        ShortcutCommand::NavigateBack,
        Some(KeyChord::new(Modifiers::ALT, "ArrowLeft")),
    );
    map.insert(
        ShortcutCommand::NavigateForward,
        Some(KeyChord::new(Modifiers::ALT, "ArrowRight")),
    );
    map.insert(
        ShortcutCommand::FindInPage,
        Some(KeyChord::new(Modifiers::CTRL, "KeyF")),
    );
    map.insert(
        ShortcutCommand::FindNext,
        Some(KeyChord::new(Modifiers::NONE, "F3")),
    );
    map.insert(
        ShortcutCommand::FindPrevious,
        Some(KeyChord::new(Modifiers::SHIFT, "F3")),
    );
    map.insert(
        ShortcutCommand::DismissOverlay,
        Some(KeyChord::new(Modifiers::NONE, "Escape")),
    );
    map.insert(
        ShortcutCommand::ToggleSidePanel,
        Some(KeyChord::new(Modifiers::ALT_SHIFT, "KeyY")),
    );
    map.insert(
        ShortcutCommand::OpenDeviceSearch,
        Some(KeyChord::new(Modifiers::ALT_SHIFT, "KeyF")),
    );
    map.insert(
        ShortcutCommand::OpenInPrivateWindow,
        Some(KeyChord::new(Modifiers::CTRL_SHIFT, "KeyN")),
    );
    map.insert(ShortcutCommand::OpenMiniPopup, None);
    map.insert(ShortcutCommand::SwitchPreviousTab, None);
    map.insert(ShortcutCommand::SwitchSplitPane, None);
    map
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoreData {
    version: u32,
    bindings: BTreeMap<ShortcutCommand, Option<KeyChord>>,
}

pub struct ShortcutStore {
    path: PathBuf,
    bindings: BTreeMap<ShortcutCommand, Option<KeyChord>>,
}

impl ShortcutStore {
    const CURRENT_VERSION: u32 = 1;
    const FILE_NAME: &'static str = "shortcuts.json";

    /// Parses `shortcuts.json` bytes without writing to disk, merging onto defaults.
    pub fn parse_bindings_bytes(
        bytes: &[u8],
    ) -> Result<BTreeMap<ShortcutCommand, Option<KeyChord>>, String> {
        let store_data: StoreData = serde_json::from_slice(bytes)
            .map_err(|e| format!("Failed to parse shortcuts bytes: {e}"))?;
        if store_data.version != Self::CURRENT_VERSION {
            return Err(format!(
                "Unsupported shortcuts version: {}",
                store_data.version
            ));
        }
        let mut bindings = default_bindings();
        for (cmd, chord) in store_data.bindings {
            bindings.insert(cmd, chord);
        }
        Ok(bindings)
    }

    /// Loads shortcuts from `<profile_naru_dir>/shortcuts.json`.
    /// If the file does not exist, initializes default bindings without writing to disk.
    /// If the file is corrupt, returns `Err(ShortcutError::CorruptStorePreserved)`
    /// while leaving the corrupt file intact on disk.
    pub fn load(profile_naru_dir: &Path) -> Result<Self, ShortcutError> {
        let path = profile_naru_dir.join(Self::FILE_NAME);
        if !path.exists() {
            return Ok(Self {
                path,
                bindings: default_bindings(),
            });
        }

        let bytes = fs::read(&path).map_err(|e| ShortcutError::Io(e.to_string()))?;
        let store_data: StoreData = match serde_json::from_slice(&bytes) {
            Ok(data) => data,
            Err(e) => {
                return Err(ShortcutError::CorruptStorePreserved(format!(
                    "Failed to parse {}: {e}",
                    path.display()
                )));
            }
        };

        // Merge loaded bindings with defaults so any newly added enum variants exist
        let mut bindings = default_bindings();
        for (cmd, chord) in store_data.bindings {
            bindings.insert(cmd, chord);
        }

        Ok(Self { path, bindings })
    }

    /// Sets or clears a binding for a command, performing conflict validation
    /// against system reserved chords, other commands, and active extensions.
    /// Automatically persists to disk upon successful modification.
    pub fn set_binding(
        &mut self,
        cmd: ShortcutCommand,
        chord: Option<KeyChord>,
        extension_chords: &[(String, String, KeyChord)],
    ) -> Result<(), ShortcutError> {
        self.validate_binding(cmd, chord.as_ref(), extension_chords)?;
        let previous = self.bindings.insert(cmd, chord);
        if let Err(err) = self.save() {
            if let Some(old) = previous { self.bindings.insert(cmd, old); } else { self.bindings.remove(&cmd); }
            return Err(err);
        }
        Ok(())
    }

    pub fn validate_binding(&self, cmd: ShortcutCommand, chord: Option<&KeyChord>,
        extension_chords: &[(String, String, KeyChord)]) -> Result<(), ShortcutError> {
        if let Some(candidate) = chord {
            // 1. Reserved system chord check
            if is_reserved_system_chord(candidate) {
                return Err(ShortcutError::ReservedSystemChord(candidate.clone()));
            }

            // 2. Conflict with other browser commands
            for (&existing_cmd, existing_chord) in &self.bindings {
                if existing_cmd != cmd {
                    if let Some(existing) = existing_chord {
                        if existing == candidate {
                            return Err(ShortcutError::ConflictWithCommand {
                                existing: existing_cmd,
                                chord: candidate.clone(),
                            });
                        }
                    }
                }
            }

            // 3. Conflict with extension chords
            for (ext_id, ext_cmd_name, ext_chord) in extension_chords {
                if ext_chord == candidate {
                    return Err(ShortcutError::ConflictWithExtension {
                        extension_id: ext_id.clone(),
                        command_name: ext_cmd_name.clone(),
                        chord: candidate.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    /// Resets all bindings to defaults and persists to disk.
    pub fn reset_all(&mut self) -> Result<(), ShortcutError> {
        let previous = std::mem::replace(&mut self.bindings, default_bindings());
        if let Err(err) = self.save() {
            self.bindings = previous;
            return Err(err);
        }
        Ok(())
    }

    pub fn bindings(&self) -> &BTreeMap<ShortcutCommand, Option<KeyChord>> {
        &self.bindings
    }

    pub fn get_binding(&self, cmd: ShortcutCommand) -> Option<&KeyChord> {
        self.bindings.get(&cmd).and_then(|opt| opt.as_ref())
    }

    pub fn find_command(&self, candidate: &KeyChord) -> Option<ShortcutCommand> {
        for (&cmd, chord) in &self.bindings {
            if let Some(c) = chord {
                if c == candidate {
                    return Some(cmd);
                }
            }
        }
        None
    }

    /// Atomically persists store to `<path>.tmp-<pid>-<uuid>` followed by MoveFileExW.
    fn save(&self) -> Result<(), ShortcutError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| ShortcutError::Io(e.to_string()))?;
        }

        let store_data = StoreData {
            version: Self::CURRENT_VERSION,
            bindings: self.bindings.clone(),
        };

        let json_bytes = serde_json::to_vec_pretty(&store_data)
            .map_err(|e| ShortcutError::Io(format!("Serialization failure: {e}")))?;

        let pid = std::process::id();
        let uuid = uuid::Uuid::new_v4();
        let file_name = self
            .path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or(Self::FILE_NAME);
        let tmp_path = self
            .path
            .with_file_name(format!("{file_name}.tmp-{pid}-{uuid}"));

        fs::write(&tmp_path, json_bytes).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            ShortcutError::Io(format!("Failed to write temporary shortcut file: {e}"))
        })?;

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let src_wide: Vec<u16> = tmp_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let dst_wide: Vec<u16> = self
                .path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            const MOVEFILE_REPLACE_EXISTING: u32 = 0x00000001;
            const MOVEFILE_WRITE_THROUGH: u32 = 0x00000008;

            #[link(name = "kernel32")]
            extern "system" {
                fn MoveFileExW(
                    lpExistingFileName: *const u16,
                    lpNewFileName: *const u16,
                    dwFlags: u32,
                ) -> i32;
            }

            let ret = unsafe {
                MoveFileExW(
                    src_wide.as_ptr(),
                    dst_wide.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            };

            if ret == 0 {
                let err = std::io::Error::last_os_error();
                let _ = fs::remove_file(&tmp_path);
                return Err(ShortcutError::Io(format!(
                    "Atomic MoveFileExW replacement failed: {err}"
                )));
            }
        }

        #[cfg(not(windows))]
        {
            fs::rename(&tmp_path, &self.path).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                ShortcutError::Io(format!("Rename replacement failed: {e}"))
            })?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_shortcuts_load_and_contain_all_commands() {
        let temp_dir = std::env::temp_dir().join(format!("naru-sc-test-{}", uuid::Uuid::new_v4()));
        let store = ShortcutStore::load(&temp_dir).expect("load defaults");

        assert_eq!(
            store.get_binding(ShortcutCommand::RestoreClosedTab),
            Some(&KeyChord::new(Modifiers::CTRL_SHIFT, "KeyT"))
        );
        assert_eq!(
            store.get_binding(ShortcutCommand::DismissOverlay),
            Some(&KeyChord::new(Modifiers::NONE, "Escape"))
        );
        assert_eq!(
            store.get_binding(ShortcutCommand::OpenInPrivateWindow),
            Some(&KeyChord::new(Modifiers::CTRL_SHIFT, "KeyN"))
        );

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn reserved_system_chords_are_rejected() {
        let temp_dir = std::env::temp_dir().join(format!("naru-sc-test-{}", uuid::Uuid::new_v4()));
        let mut store = ShortcutStore::load(&temp_dir).expect("load defaults");

        // 1. Alt+F4
        let alt_f4 = KeyChord::new(Modifiers::ALT, "F4");
        assert!(is_reserved_system_chord(&alt_f4));
        let res = store.set_binding(ShortcutCommand::OpenMiniPopup, Some(alt_f4), &[]);
        assert!(matches!(res, Err(ShortcutError::ReservedSystemChord(_))));

        // 2. Plain character without ctrl/alt
        let plain_a = KeyChord::new(Modifiers::NONE, "KeyA");
        assert!(is_reserved_system_chord(&plain_a));
        let res = store.set_binding(ShortcutCommand::OpenMiniPopup, Some(plain_a), &[]);
        assert!(matches!(res, Err(ShortcutError::ReservedSystemChord(_))));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn conflicting_chords_are_rejected() {
        let temp_dir = std::env::temp_dir().join(format!("naru-sc-test-{}", uuid::Uuid::new_v4()));
        let mut store = ShortcutStore::load(&temp_dir).expect("load defaults");

        // FocusAddressBar is already Ctrl+L
        let ctrl_l = KeyChord::new(Modifiers::CTRL, "KeyL");
        let res = store.set_binding(ShortcutCommand::OpenMiniPopup, Some(ctrl_l), &[]);
        assert!(matches!(
            res,
            Err(ShortcutError::ConflictWithCommand {
                existing: ShortcutCommand::FocusAddressBar,
                ..
            })
        ));

        // Extension conflict
        let ext_chord = KeyChord::new(Modifiers::CTRL_SHIFT, "KeyX");
        let extensions = vec![(
            "ext-123".to_string(),
            "toggle_tool".to_string(),
            ext_chord.clone(),
        )];
        let res = store.set_binding(ShortcutCommand::OpenMiniPopup, Some(ext_chord), &extensions);
        assert!(matches!(
            res,
            Err(ShortcutError::ConflictWithExtension { .. })
        ));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn custom_binding_round_trip_and_persistence() {
        let temp_dir = std::env::temp_dir().join(format!("naru-sc-test-{}", uuid::Uuid::new_v4()));
        let mut store = ShortcutStore::load(&temp_dir).expect("load defaults");

        let custom_chord = KeyChord::new(Modifiers::CTRL_SHIFT, "KeyK");
        store
            .set_binding(
                ShortcutCommand::OpenMiniPopup,
                Some(custom_chord.clone()),
                &[],
            )
            .expect("save custom chord");

        // Reload from disk
        let reloaded = ShortcutStore::load(&temp_dir).expect("reload");
        assert_eq!(
            reloaded.get_binding(ShortcutCommand::OpenMiniPopup),
            Some(&custom_chord)
        );

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn corrupt_shortcuts_file_is_preserved_and_rejected() {
        let temp_dir = std::env::temp_dir().join(format!("naru-sc-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).expect("create test dir");
        let path = temp_dir.join("shortcuts.json");
        fs::write(&path, b"{\"corrupt\": true").expect("write corrupt json");

        let res = ShortcutStore::load(&temp_dir);
        assert!(matches!(res, Err(ShortcutError::CorruptStorePreserved(_))));

        // Corrupt file must still be present
        assert!(path.exists());
        assert_eq!(
            fs::read(&path).expect("read preserved corrupt"),
            b"{\"corrupt\": true"
        );

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
