use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::dict::{self, LookupState};
use crate::library::read_json;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Profile {
    #[default]
    Ja,
    En,
}

impl Profile {
    pub fn id(self) -> &'static str {
        match self {
            Self::Ja => "ja",
            Self::En => "en",
        }
    }

    pub fn dict_dir(self, root: &Path) -> PathBuf {
        root.join(match self {
            Self::Ja => "Dictionaries",
            Self::En => "Profiles/en",
        })
    }

    pub fn dict_config(self, root: &Path) -> PathBuf {
        self.dict_dir(root).join(match self {
            Self::Ja => "config.json",
            Self::En => "dict_config.json",
        })
    }

    pub fn anki_config(self, root: &Path) -> PathBuf {
        match self {
            Self::Ja => root.join("anki_config.json"),
            Self::En => root.join("Profiles/en/anki_config.json"),
        }
    }
}

pub(crate) struct Profiles {
    pub root: PathBuf,
    active: RwLock<Profile>,
}

impl Profiles {
    pub fn open(root: PathBuf) -> Self {
        let active = read_json(&root.join("Profiles/active.json")).unwrap_or_default();
        Self {root, active: RwLock::new(active)}
    }

    pub fn current(&self) -> Profile {
        *self.active.read().unwrap()
    }

    fn select(&self, profile: Profile) -> Result<(), String> {
        let mut active = self.active.write().unwrap();
        save(&self.root.join("Profiles/active.json"), &profile)?;
        *active = profile;
        Ok(())
    }
}

pub(crate) fn active(app: &AppHandle) -> Profile {
    app.state::<Profiles>().current()
}

// Never expose an incompletely written configuration to concurrent readers.
pub(crate) fn save(path: &Path, data: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
    fs::write(&tmp, bytes)
        .and_then(|_| crate::library::rename_retrying(&tmp, path))
        .map_err(|e| {
            let _ = fs::remove_file(tmp);
            e.to_string()
        })
}

#[tauri::command]
pub fn profile_get_active(app: AppHandle) -> String {
    active(&app).id().into()
}

#[tauri::command(async)]
pub fn profile_set_active(app: AppHandle, state: State<LookupState>, profile: String) -> Result<String, String> {
    let next = match profile.as_str() {
        "ja" => Profile::Ja,
        "en" => Profile::En,
        _ => return Err("Expected profile ja or en".into()),
    };
    {
        let _engine = state.lock_for_update();
        app.state::<Profiles>().select(next)?;
        app.emit("belldandy://profile-changed", &profile).map_err(|e| e.to_string())?;
    }
    dict::load_engine(&app);
    Ok(profile)
}

#[cfg(test)]
pub(crate) struct TestRoot(pub PathBuf);

#[cfg(test)]
impl TestRoot {
    pub fn new() -> Self {
        Self(Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(uuid::Uuid::new_v4().to_string()))
    }
}

#[cfg(test)]
impl Drop for TestRoot {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

#[test]
fn active_persists_and_legacy_paths_are_unchanged() {
    let root = TestRoot::new();
    let store = Profiles::open(root.0.clone());
    assert_eq!(store.current(), Profile::Ja);
    assert_eq!(Profile::Ja.dict_config(&root.0),root.0.join("Dictionaries/config.json"));
    assert_eq!(Profile::Ja.anki_config(&root.0),root.0.join("anki_config.json"));
    store.select(Profile::En).unwrap();
    assert_eq!(Profiles::open(root.0.clone()).current(),Profile::En);
    assert_eq!(Profile::En.dict_config(&root.0),root.0.join("Profiles/en/dict_config.json"));
    assert_eq!(Profile::En.anki_config(&root.0),root.0.join("Profiles/en/anki_config.json"));
    assert!(serde_json::from_str::<Profile>(r#""../ja""#).is_err());
    store.select(Profile::Ja).unwrap();
    assert_eq!(Profiles::open(root.0.clone()).current(),Profile::Ja);
}
