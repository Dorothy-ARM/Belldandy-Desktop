use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use tauri::{AppHandle, Manager, State};

use crate::dict;
use crate::hachidori::Hachidori;
use crate::library;
use crate::local_audio;
use crate::sasayaki;
use crate::profiles::{self, Profile, Profiles};

static LOCAL_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .no_proxy()
        .build()
        .unwrap()
});

fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn http_client_for(url: &str) -> Result<reqwest::Client, String> {
    if is_loopback_url(url) {
        return Ok(LOCAL_CLIENT.clone());
    }
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|e| e.to_string())
}

#[derive(Default)]
pub struct AnkiState {
    pub reachable: AtomicBool,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AnkiCardFormat {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub selected_deck: Option<String>,
    #[serde(default)]
    pub selected_note_type: Option<String>,
    #[serde(default)]
    pub field_mappings: HashMap<String, String>,
    #[serde(default)]
    pub tags: String,
    #[serde(default = "default_format_icon")]
    pub icon: String,
}

fn default_format_icon() -> String {
    "plus-square".to_string()
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NoteType {
    pub name: String,
    pub fields: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "lowercase")]
pub enum DuplicateScope {
    #[default]
    Collection,
    Deck,
    Deckroot,
}

#[derive(Serialize, Deserialize, Clone, Copy, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum DuplicateBehavior {
    #[default]
    Prevent,
    Add,
    Overwrite,
}

#[derive(Serialize, Deserialize, Clone, Copy, Default)]
#[serde(rename_all = "lowercase")]
pub enum SasayakiAudioFormat {
    #[default]
    Mp3,
    Opus,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AudioSource {
    pub name: String,
    pub url: String,
    pub is_enabled: bool,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct AnkiConfig {
    #[serde(default)]
    pub profile: Profile,
    pub disabled: bool,
    pub url: Option<String>,
    pub api_key: Option<String>,
    pub duplicate_scope: DuplicateScope,
    pub check_all_models: bool,
    pub force_sync: bool,
    #[serde(skip_serializing)]
    pub allow_dupes: bool,
    pub duplicate_behavior: DuplicateBehavior,
    pub disable_show_notes: bool,
    pub compact_glossaries: bool,
    pub card_formats: Vec<AnkiCardFormat>,
    pub hachidori_card_formats: Vec<AnkiCardFormat>,
    pub available_decks: Vec<String>,
    pub available_note_types: Vec<NoteType>,
    pub selected_glossary_fallback: String,
    pub popup_selection_text_fallback: String,
    pub show_all_handlebars: bool,
    pub audio_sources: Vec<AudioSource>,
    pub audio_enable_autoplay: bool,
    #[serde(default = "default_audio_volume")]
    pub audio_volume: f64,
    pub enable_local_audio: bool,
    pub local_audio_path: Option<String>,
}

impl AnkiConfig {
    fn formats(&self, app: &AppHandle) -> &[AnkiCardFormat] {
        if self.profile == Profile::Ja && app.state::<Hachidori>().use_hachidori() {
            &self.hachidori_card_formats
        } else {
            &self.card_formats
        }
    }
}

fn default_audio_volume() -> f64 {
    1.0
}

// Keep a single copy of connection settings (including the secret) in the
// legacy file. English writes patch only these keys, preserving Japanese cards
// and even unknown fields from backups.
const SHARED: [&str;7] = ["url","apiKey","localAudioPath","enableLocalAudio","audioSources","audioEnableAutoplay","audioVolume"];
static CONFIG_IO: Mutex<()> = Mutex::new(());

fn read_settings(root: &Path, profile: Profile) -> AnkiConfig {
    let _guard = CONFIG_IO.lock().unwrap();
    let global = library::read_json::<Value>(&Profile::Ja.anki_config(root))
        .unwrap_or_else(|| json!({"url":"http://127.0.0.1:8765"}));
    let value = if profile == Profile::Ja {
        global
    } else {
        let mut local = library::read_json::<Map<String,Value>>(&profile.anki_config(root)).unwrap_or_default();
        for key in SHARED {
            if let Some(value) = global.get(key) {
                local.insert(key.into(),value.clone());
            } else {
                local.remove(key);
            }
        }
        Value::Object(local)
    };
    let mut config: AnkiConfig = serde_json::from_value(value).unwrap_or_else(|_| AnkiConfig {
        url: Some("http://127.0.0.1:8765".into()), audio_volume:1.0, ..Default::default()
    });
    config.profile = profile;
    if config.allow_dupes {
        config.duplicate_behavior = DuplicateBehavior::Add;
    }
    config
}

pub fn load_config(app: &AppHandle) -> AnkiConfig {
    config_for(app, None)
}

fn config_for(app: &AppHandle, profile: Option<Profile>) -> AnkiConfig {
    let store = app.state::<Profiles>();
    read_settings(&store.root, profile.unwrap_or_else(|| store.current()))
}

fn write_settings(root: &Path, config: &AnkiConfig) -> Result<(),String> {
    let _guard = CONFIG_IO.lock().unwrap();
    let global_path = Profile::Ja.anki_config(root);
    if config.profile == Profile::Ja {
        return profiles::save(&global_path, config);
    }
    let mut global = match fs::read(&global_path) {
        Ok(bytes) => serde_json::from_slice::<Map<String, Value>>(&bytes).map_err(|e|e.to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut local = serde_json::to_value(config).map_err(|e|e.to_string())?;
    for key in SHARED {
        if let Some(value) = local.as_object_mut().unwrap().remove(key) {
            global.insert(key.into(),value);
        }
    }
    profiles::save(&config.profile.anki_config(root),&local)?;
    profiles::save(&global_path,&global)
}

fn save_config(app: &AppHandle, config: &AnkiConfig) -> Result<(),String> {
    write_settings(&app.state::<Profiles>().root, config)
}

pub(crate) fn update_handlebar(app: &AppHandle, old: &str, new: &str) {
    let store = app.state::<Profiles>();
    for profile in [Profile::Ja,Profile::En] {
        if !profile.anki_config(&store.root).exists() {continue;}
        let mut config = read_settings(&store.root, profile);
        let mut changed = false;
        for card_format in &mut config.card_formats {
            for mapping in card_format.field_mappings.values_mut() {
                for suffix in ["", "-brief", "-no-dictionary"] {
                    let from = format!("{{single-glossary-{old}{suffix}}}");
                    if mapping.contains(&from) {
                        *mapping = mapping.replace(&from, &format!("{{single-glossary-{new}{suffix}}}"));
                        changed = true;
                    }
                }
            }
        }
        if changed { let _ = save_config(app, &config); }
    }
}

fn note_type<'a>(config: &'a AnkiConfig, format: &AnkiCardFormat) -> Option<&'a NoteType> {
    let name = format.selected_note_type.as_deref()?;
    config.available_note_types.iter().find(|n| n.name == name)
}

fn first_field<'a>(config: &'a AnkiConfig, format: &AnkiCardFormat) -> Option<&'a String> {
    note_type(config, format).and_then(|n| n.fields.first())
}

fn valid_format_flags(config: &AnkiConfig, formats: &[AnkiCardFormat]) -> Vec<bool> {
    formats
        .iter()
        .map(|f| {
            first_field(config, f)
                .and_then(|field| f.field_mappings.get(field))
                .is_some_and(|m| !m.is_empty())
        })
        .collect()
}

fn needs_audio(formats: &[AnkiCardFormat]) -> bool {
    formats
        .iter()
        .any(|f| f.field_mappings.values().any(|v| v == "{audio}"))
}

async fn anki_request_timeout(
    config: &AnkiConfig,
    action: &str,
    params: Value,
    timeout_secs: u64,
) -> Result<Value, String> {
    let url = config.url.as_deref().ok_or("Invalid URL specified")?;
    let mut body = Map::new();
    body.insert("action".into(), json!(action));
    body.insert("version".into(), json!(6));
    if !params.is_null() {
        body.insert("params".into(), params);
    }
    if let Some(key) = &config.api_key
        && !key.is_empty()
    {
        body.insert("key".into(), json!(key));
    }

    let client = http_client_for(url)?;
    let resp = client
        .post(url)
        .json(&Value::Object(body))
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_str(&text).map_err(|e| format!("{e}: {text}"))?;

    if let Some(err) = json.get("error").and_then(|e| e.as_str())
        && !err.is_empty()
    {
        return Err(err.to_string());
    }
    Ok(json.get("result").cloned().unwrap_or(json))
}

async fn anki_request(config: &AnkiConfig, action: &str, params: Value) -> Result<Value, String> {
    anki_request_timeout(config, action, params, 10).await
}

fn local_anki(config: &AnkiConfig) -> bool {
    config.url.as_deref().is_some_and(is_loopback_url)
}

fn duplicate_options(config: &AnkiConfig, deck: &str) -> Value {
    let mut options = Map::new();
    match config.duplicate_scope {
        DuplicateScope::Collection => {
            options.insert("duplicateScope".into(), json!("collection"));
        }
        DuplicateScope::Deck | DuplicateScope::Deckroot => {
            options.insert("duplicateScope".into(), json!("deck"));
            if matches!(config.duplicate_scope, DuplicateScope::Deckroot) {
                let root = deck.split("::").next().unwrap_or(deck);
                options.insert(
                    "duplicateScopeOptions".into(),
                    json!({ "deckName": root, "checkChildren": true }),
                );
            }
        }
    }
    if config.check_all_models {
        let mut dso = options
            .get("duplicateScopeOptions")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        dso.insert("checkAllModels".into(), json!(true));
        options.insert("duplicateScopeOptions".into(), Value::Object(dso));
    }
    Value::Object(options)
}

#[derive(Deserialize)]
struct MiningPitch {
    #[serde(default)]
    transcriptions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiningContext {
    #[serde(default)]
    pub profile: Option<Profile>,
    #[serde(default)]
    pitches: Option<Vec<MiningPitch>>,
    #[serde(default)]
    selected_sense: Option<String>,
    #[serde(default)]
    pub sentence: String,
    #[serde(default)]
    pub cloze_offset: Option<i64>,
    #[serde(default)]
    pub document_title: Option<String>,
    #[serde(default)]
    pub book_id: Option<String>,
    #[serde(default)]
    pub sasayaki_cue: Option<String>,
    #[serde(default)]
    pub sasayaki_cue_text: Option<String>,
    #[serde(default)]
    pub sasayaki_cue_offset: Option<usize>,
    #[serde(default)]
    pub sasayaki_audio_format: SasayakiAudioFormat,
    #[serde(default)]
    pub field_overrides: Option<HashMap<String, String>>,
    #[serde(default)]
    pub tags_override: Option<String>,
}

#[derive(Deserialize)]
struct DictionaryMedia {
    dictionary: String,
    path: String,
    filename: String,
}

static RE_GLOSSARY_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(<li data-dictionary="[^"]*">)<i>[^<]*</i> "#).unwrap());
static RE_GLOSSARY_DICT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<li data-dictionary="(?P<dict>[^"]+)"><i>(?P<label>[^<]*)</i> "#).unwrap()
});
static RE_SVG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<svg\b.*?</svg>").unwrap());
static RE_HANDLEBAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());

fn strip_glossary_headers(html: &str) -> String {
    RE_GLOSSARY_HEADER.replace_all(html, "$1").into_owned()
}

fn strip_dictionary_name(html: &str) -> String {
    RE_GLOSSARY_DICT_NAME
        .replace_all(html, |caps: &Captures| {
            let dict = &caps["dict"];
            let label = &caps["label"];
            let stripped = label.replace(&format!(", {dict})"), ")");
            if stripped == format!("({dict})") {
                format!("<li data-dictionary=\"{dict}\">")
            } else {
                format!("<li data-dictionary=\"{dict}\"><i>{stripped}</i> ")
            }
        })
        .into_owned()
}

fn first_pitch_accent_graph(html: &str) -> String {
    RE_SVG
        .find(html)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

fn cloze_parts(sentence: &str, matched: &str, offset: Option<i64>) -> (String, String, String) {
    if matched.is_empty() {
        return (sentence.to_string(), String::new(), String::new());
    }
    let byte_pos = offset
        .filter(|o| *o >= 0)
        .and_then(|o| utf16_to_byte(sentence, o as usize))
        .filter(|&p| sentence[p..].starts_with(matched))
        .or_else(|| sentence.find(matched));
    if let Some(pos) = byte_pos {
        let prefix = sentence[..pos].to_string();
        let body = matched.to_string();
        let suffix = sentence[pos + matched.len()..].to_string();
        (prefix, body, suffix)
    } else {
        (sentence.to_string(), String::new(), String::new())
    }
}

fn cue_cloze_parts(
    context: &MiningContext,
    cue_text: Option<&str>,
    matched: &str,
) -> (String, String, String) {
    match cue_text {
        Some(sentence) => {
            let offset = context
                .sasayaki_cue_offset
                .and_then(|i| sasayaki::RE_CHARACTER.find_iter(sentence).nth(i))
                .map(|m| sentence[..m.start()].encode_utf16().count() as i64);
            cloze_parts(sentence, matched, offset)
        }
        None => cloze_parts(&context.sentence, matched, context.cloze_offset),
    }
}

pub(crate) fn utf16_to_byte(s: &str, utf16_offset: usize) -> Option<usize> {
    let mut units = 0;
    for (byte_idx, ch) in s.char_indices() {
        if units == utf16_offset {
            return Some(byte_idx);
        }
        units += ch.len_utf16();
    }
    if units == utf16_offset {
        Some(s.len())
    } else {
        None
    }
}

fn first_glossary(
    app: &AppHandle,
    profile: Profile,
    category: Option<dict::DictionaryCategory>,
    single_glossaries: &HashMap<String, String>,
) -> String {
    for (title, dict_category) in dict::term_dict_categories(app,profile) {
        if dict_category == dict::DictionaryCategory::Exclude {
            continue;
        }
        if category.is_some_and(|c| c != dict_category) {
            continue;
        }
        if let Some(g) = single_glossaries.get(&title) {
            return g.clone();
        }
    }
    String::new()
}

fn ipa(context: &MiningContext, content: &HashMap<String,String>, lookup: impl FnOnce() -> Vec<String>) -> String {
    let serialized = content.get("pitches").and_then(|v|serde_json::from_str::<Vec<MiningPitch>>(v).ok());
    let groups = context.pitches.as_ref().or(serialized.as_ref());
    let transcriptions = match groups {
        Some(groups) => groups.iter().flat_map(|p|p.transcriptions.iter().cloned()).collect(),
        None => lookup(),
    };
    let mut unique = Vec::new();
    for text in &transcriptions {
        let text = text.trim();
        if !text.is_empty() && !unique.contains(&text) {unique.push(text);}
    }
    if unique.is_empty() {
        content.get("reading").cloned().unwrap_or_default()
    } else {
        unique.join(", ")
    }
}

fn selected_sense(context: &MiningContext, content: &HashMap<String,String>, first: impl FnOnce() -> String) -> String {
    [context.selected_sense.as_ref(),content.get("selectedSense"),content.get("popupSelectionText")]
        .into_iter().flatten().find(|s|!s.trim().is_empty()).cloned().unwrap_or_else(first)
}

fn handlebar_to_value(
    app: &AppHandle,
    config: &AnkiConfig,
    handlebar: &str,
    context: &MiningContext,
    sasayaki_cue: Option<&str>,
    content: &HashMap<String, String>,
    single_glossaries: &HashMap<String, String>,
) -> String {
    let get = |k: &str| content.get(k).cloned().unwrap_or_default();

    if let Some(rest) = handlebar.strip_prefix("{single-glossary-") {
        let name = rest.trim_end_matches('}');
        if let Some(base) = name.strip_suffix("-brief") {
            return strip_glossary_headers(
                single_glossaries
                    .get(base)
                    .map(String::as_str)
                    .unwrap_or(""),
            );
        }
        if let Some(base) = name.strip_suffix("-no-dictionary") {
            return strip_dictionary_name(
                single_glossaries
                    .get(base)
                    .map(String::as_str)
                    .unwrap_or(""),
            );
        }
        return single_glossaries.get(name).cloned().unwrap_or_default();
    }

    let resolve_fallback = |fallback: &str| {
        if fallback.is_empty()
            || fallback.starts_with("{selected-glossary")
            || fallback == "{popup-selection-text}"
        {
            String::new()
        } else {
            handlebar_to_value(
                app,
                config,
                fallback,
                context,
                sasayaki_cue,
                content,
                single_glossaries,
            )
        }
    };

    let selected_glossary = || {
        let selected = get("selectedDictionary");
        single_glossaries
            .get(&selected)
            .cloned()
            .unwrap_or_else(|| resolve_fallback(&config.selected_glossary_fallback))
    };

    let definition =
        |category: dict::DictionaryCategory| first_glossary(app,config.profile, Some(category), single_glossaries);
    let definition_fallback = |primary: dict::DictionaryCategory,
                               secondary: dict::DictionaryCategory| {
        let glossary = definition(primary);
        if glossary.is_empty() {
            definition(secondary)
        } else {
            glossary
        }
    };
    use dict::DictionaryCategory::{Bilingual, Monolingual};

    match handlebar {
        "{expression}" => get("expression"),
        "{reading}" => get("reading"),
        "{ipa}" => ipa(context, content, || dict::transcriptions(app,config.profile,&get("expression"),&get("reading"))),
        "{short-sentence}" => crate::short_sentence::extract(&context.sentence,&get("matched"),context.cloze_offset),
        "{selected-sense}" => selected_sense(context,content,||first_glossary(app,config.profile,None,single_glossaries)),
        "{furigana}" => get("furigana"),
        "{furigana-plain}" => get("furiganaPlain"),
        "{glossary}" => get("glossary"),
        "{glossary-brief}" => strip_glossary_headers(&get("glossary")),
        "{glossary-no-dictionary}" => strip_dictionary_name(&get("glossary")),
        "{glossary-first}" => first_glossary(app,config.profile, None, single_glossaries),
        "{glossary-first-brief}" => {
            strip_glossary_headers(&first_glossary(app,config.profile, None, single_glossaries))
        }
        "{glossary-first-no-dictionary}" => {
            strip_dictionary_name(&first_glossary(app,config.profile, None, single_glossaries))
        }
        "{monolingual-definition}" => definition(Monolingual),
        "{monolingual-definition-brief}" => strip_glossary_headers(&definition(Monolingual)),
        "{monolingual-definition-no-dictionary}" => strip_dictionary_name(&definition(Monolingual)),
        "{bilingual-definition}" => definition(Bilingual),
        "{bilingual-definition-brief}" => strip_glossary_headers(&definition(Bilingual)),
        "{bilingual-definition-no-dictionary}" => strip_dictionary_name(&definition(Bilingual)),
        "{monolingual-definition-fallback}" => definition_fallback(Monolingual, Bilingual),
        "{monolingual-definition-fallback-brief}" => {
            strip_glossary_headers(&definition_fallback(Monolingual, Bilingual))
        }
        "{monolingual-definition-fallback-no-dictionary}" => {
            strip_dictionary_name(&definition_fallback(Monolingual, Bilingual))
        }
        "{bilingual-definition-fallback}" => definition_fallback(Bilingual, Monolingual),
        "{bilingual-definition-fallback-brief}" => {
            strip_glossary_headers(&definition_fallback(Bilingual, Monolingual))
        }
        "{bilingual-definition-fallback-no-dictionary}" => {
            strip_dictionary_name(&definition_fallback(Bilingual, Monolingual))
        }
        "{selected-glossary}" => selected_glossary(),
        "{selected-glossary-brief}" => strip_glossary_headers(&selected_glossary()),
        "{selected-glossary-no-dictionary}" => strip_dictionary_name(&selected_glossary()),
        "{frequencies}" => get("frequenciesHtml"),
        "{frequency-harmonic-rank}" => get("freqHarmonicRank"),
        "{pitch-accent-positions}" => get("pitchPositions"),
        "{pitch-accent-categories}" => get("pitchCategories"),
        "{pitch-accent-graphs}" => get("pitchAccentGraphs"),
        "{pitch-accent-graphs-first}" => first_pitch_accent_graph(&get("pitchAccentGraphs")),
        "{sentence}" => {
            let (p, b, s) = cloze_parts(&context.sentence, &get("matched"), context.cloze_offset);
            format!("{p}<b>{b}</b>{s}")
        }
        "{cloze-prefix}" => cloze_parts(&context.sentence, &get("matched"), context.cloze_offset).0,
        "{cloze-body}" => cloze_parts(&context.sentence, &get("matched"), context.cloze_offset).1,
        "{cloze-suffix}" => cloze_parts(&context.sentence, &get("matched"), context.cloze_offset).2,
        "{sasayaki-cue}" => {
            let (p, b, s) = cue_cloze_parts(context, sasayaki_cue, &get("matched"));
            format!("{p}<b>{b}</b>{s}")
        }
        "{sasayaki-cue-prefix}" => cue_cloze_parts(context, sasayaki_cue, &get("matched")).0,
        "{sasayaki-cue-body}" => cue_cloze_parts(context, sasayaki_cue, &get("matched")).1,
        "{sasayaki-cue-suffix}" => cue_cloze_parts(context, sasayaki_cue, &get("matched")).2,
        "{popup-selection-text}" => {
            let selection = get("popupSelectionText");
            if selection.is_empty() {
                resolve_fallback(&config.popup_selection_text_fallback)
            } else {
                selection
            }
        }
        "{document-title}" => context.document_title.clone().unwrap_or_default(),
        "{audio}" => get("audio"),
        _ => String::new(),
    }
}

fn parse_single_glossaries(content: &HashMap<String, String>) -> HashMap<String, String> {
    content
        .get("singleGlossaries")
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or_default()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupAnkiConfig {
    use_anki_connect: bool,
    duplicate_behavior: DuplicateBehavior,
    disable_show_notes: bool,
    compact_glossaries_anki: bool,
    card_format_count: usize,
    valid_format_flags: Vec<bool>,
    card_format_icons: Vec<String>,
    excluded_dictionaries: Vec<String>,
    needs_audio: bool,
    audio_sources: Vec<AudioSource>,
    audio_enable_autoplay: bool,
    audio_volume: f64,
}

#[tauri::command(async)]
pub fn anki_config(app: AppHandle, profile: Option<Profile>) -> PopupAnkiConfig {
    let config = config_for(&app, profile);
    let formats = config.formats(&app);
    PopupAnkiConfig {
        use_anki_connect: true,
        duplicate_behavior: config.duplicate_behavior,
        disable_show_notes: config.disable_show_notes,
        compact_glossaries_anki: config.compact_glossaries,
        card_format_count: if config.disabled { 0 } else { formats.len() },
        valid_format_flags: valid_format_flags(&config, formats),
        card_format_icons: formats.iter().map(|f| f.icon.clone()).collect(),
        excluded_dictionaries: dict::term_dict_categories(&app,config.profile)
            .into_iter()
            .filter(|(_, c)| *c == dict::DictionaryCategory::Exclude)
            .map(|(title, _)| title)
            .collect(),
        needs_audio: needs_audio(formats),
        audio_sources: config
            .audio_sources
            .iter()
            .filter(|s| s.is_enabled)
            .cloned()
            .collect(),
        audio_enable_autoplay: config.audio_enable_autoplay,
        audio_volume: config.audio_volume,
    }
}

pub async fn fetch_audio_source_list(app: &AppHandle, uri: &str) -> Result<Vec<u8>, String> {
    let query = uri.split_once('?').map(|(_, q)| q).unwrap_or("");
    let target = query
        .split('&')
        .find_map(|p| p.strip_prefix("url="))
        .ok_or("missing url")?;
    let target = urlencoding::decode(target)
        .map_err(|e| e.to_string())?
        .into_owned();
    if target.starts_with("local-audio://") {
        let app = app.clone();
        return tauri::async_runtime::spawn_blocking(move || local_audio::source_list(&app, &target))
            .await
            .map_err(|e| e.to_string());
    }
    let client = http_client_for(&target)?;
    let resp = client
        .get(&target)
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    checked_audio_response(resp).await
}

async fn checked_audio_response(resp: reqwest::Response) -> Result<Vec<u8>, String> {
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let html = resp.headers().get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|mime| mime.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("text/html"));
    if html {
        return Err("Invalid audio response".into());
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let body = bytes.trim_ascii_start();
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body).trim_ascii_start();
    if body.is_empty() || body.get(..5).is_some_and(|prefix|
        prefix.eq_ignore_ascii_case(b"<html") || prefix.eq_ignore_ascii_case(b"<!doc"))
    {
        return Err("Invalid audio response".into());
    }
    Ok(bytes.to_vec())
}

#[tauri::command(async)]
pub fn anki_get_settings(app: AppHandle, profile: Option<Profile>) -> AnkiConfig {
    config_for(&app, profile)
}

#[tauri::command]
pub fn anki_reachable(state: State<AnkiState>) -> bool {
    state.reachable.load(Ordering::Relaxed)
}

#[tauri::command]
pub fn anki_save_settings(app: AppHandle, config: AnkiConfig) -> Result<(),String> {
    save_config(&app, &config)
}

#[tauri::command]
pub async fn anki_ping(app: AppHandle) -> bool {
    let config = load_config(&app);
    let reachable = !config.disabled
        && anki_request_timeout(&config, "version", Value::Null, 2)
            .await
            .is_ok();
    app.state::<AnkiState>()
        .reachable
        .store(reachable, Ordering::Relaxed);
    reachable
}

fn field_template(profile: Profile, note_type: &str) -> Option<Vec<(&'static str, &'static str)>> {
    match note_type {
        name if profile == Profile::En && (name == "Lapis" || name.starts_with("Lapis-EN")) => Some(vec![
            ("Expression", "{expression}"),
            ("ExpressionFurigana", ""),
            ("ExpressionReading", "{ipa}"),
            ("ExpressionAudio", "{audio}"),
            ("SelectionText", "{popup-selection-text}"),
            ("MainDefinition", "{glossary-first}"),
            ("Sentence", "{sentence}"),
            ("ShortSentence", "{short-sentence}"),
            ("SentenceAudio", "{sasayaki-audio}"),
            ("Picture", "{book-cover}"),
            ("Glossary", "{glossary}"),
            ("Frequency", "{frequencies}"),
            ("FreqSort", "{frequency-harmonic-rank}"),
            ("MiscInfo", "{document-title}"),
        ]),
        "Lapis" | "Kiku" => Some(vec![
            ("Expression", "{expression}"),
            ("ExpressionFurigana", "{furigana-plain}"),
            ("ExpressionReading", "{reading}"),
            ("ExpressionAudio", "{audio}"),
            ("SelectionText", "{popup-selection-text}"),
            ("MainDefinition", "{glossary-first}"),
            ("Sentence", "{sentence}"),
            ("SentenceAudio", "{sasayaki-audio}"),
            ("Picture", "{book-cover}"),
            ("Glossary", "{glossary}"),
            ("PitchPosition", "{pitch-accent-positions}"),
            ("PitchCategories", "{pitch-accent-categories}"),
            ("Frequency", "{frequencies}"),
            ("FreqSort", "{frequency-harmonic-rank}"),
            ("MiscInfo", "{document-title}"),
        ]),
        "Senren" => Some(vec![
            ("word", "{expression}"),
            ("reading", "{reading}"),
            (
                "sentence",
                "<span class=\"group\">{cloze-prefix}<span class=\"highlight\">{cloze-body}</span>{cloze-suffix}</span>",
            ),
            ("selectionText", "{popup-selection-text}"),
            ("definition", "{glossary-first}"),
            ("wordAudio", "{audio}"),
            ("sentenceAudio", "{sasayaki-audio}"),
            ("picture", "{book-cover}"),
            ("glossary", "{glossary}"),
            ("pitchPositions", "{pitch-accent-positions}"),
            ("pitchCategories", "{pitch-accent-categories}"),
            ("frequencies", "{frequencies}"),
            ("freqSort", "{frequency-harmonic-rank}"),
            ("miscInfo", "{document-title}"),
        ]),
        _ => None,
    }
}

fn autofill_field_mappings(profile: Profile, format: &mut AnkiCardFormat, note_types: &[NoteType]) {
    let Some(note_type_name) = format.selected_note_type.as_deref() else {
        return;
    };
    let Some(template) = field_template(profile, note_type_name) else {
        return;
    };
    let Some(note_type) = note_types.iter().find(|n| n.name == note_type_name) else {
        return;
    };
    if note_type
        .fields
        .iter()
        .any(|f| format.field_mappings.contains_key(f))
    {
        return;
    }
    let template: HashMap<&str, &str> = template.into_iter().collect();
    for field in &note_type.fields {
        if let Some(mapping) = template.get(field.as_str()) {
            format
                .field_mappings
                .insert(field.clone(), mapping.to_string());
        }
    }
}

fn update_card_formats(config: &mut AnkiConfig, hachidori: bool) {
    let formats = if hachidori {
        &mut config.hachidori_card_formats
    } else {
        &mut config.card_formats
    };
    if formats.is_empty() {
        formats.push(AnkiCardFormat {
            id: uuid::Uuid::new_v4().to_string(),
            name: "Default".to_string(),
            selected_deck: None,
            selected_note_type: None,
            field_mappings: HashMap::new(),
            tags: "hoshi".to_string(),
            icon: default_format_icon(),
        });
    }

    let default_deck = config
        .available_decks
        .iter()
        .find(|d| !d.eq_ignore_ascii_case("Default"))
        .or_else(|| config.available_decks.first())
        .cloned();
    let default_note_type = config.available_note_types.iter()
        .find(|n| config.profile == Profile::En && n.name == "Lapis-EN")
        .or_else(|| config.available_note_types.first()).map(|n|n.name.clone());
    for format in formats {
        let deck_valid = format
            .selected_deck
            .as_ref()
            .is_some_and(|d| config.available_decks.contains(d));
        if !deck_valid {
            format.selected_deck = default_deck.clone();
        }
        let model_valid = format
            .selected_note_type
            .as_ref()
            .is_some_and(|m| config.available_note_types.iter().any(|n| &n.name == m));
        if !model_valid {
            format.selected_note_type = default_note_type.clone();
            format.field_mappings.clear();
        }
        autofill_field_mappings(config.profile, format, &config.available_note_types);
    }
}

#[tauri::command]
pub fn anki_autofill_fields(app: AppHandle, format_id: String, profile: Option<Profile>) -> Result<AnkiConfig,String> {
    let mut config = config_for(&app, profile);
    let formats = if config.profile == Profile::Ja && app.state::<Hachidori>().use_hachidori() {
        &mut config.hachidori_card_formats
    } else {
        &mut config.card_formats
    };
    if let Some(format) = formats.iter_mut().find(|f| f.id == format_id) {
        autofill_field_mappings(config.profile, format, &config.available_note_types);
        save_config(&app, &config)?;
    }
    Ok(config)
}

fn parse_result<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|e| format!("{e}: {value}"))
}

async fn fetch_decks_and_note_types(
    config: &AnkiConfig,
) -> Result<(Vec<String>, Vec<NoteType>), String> {
    let decks: Vec<String> = parse_result(anki_request(config, "deckNames", Value::Null).await?)?;
    let models: Vec<String> = parse_result(anki_request(config, "modelNames", Value::Null).await?)?;

    let mut note_types = Vec::new();
    for model in models {
        let fields: Vec<String> = parse_result(
            anki_request(config, "modelFieldNames", json!({ "modelName": model })).await?,
        )?;
        note_types.push(NoteType {
            name: model,
            fields,
        });
    }
    Ok((decks, note_types))
}

#[tauri::command]
pub async fn anki_fetch(app: AppHandle, state: State<'_, AnkiState>, profile: Option<Profile>) -> Result<AnkiConfig, String> {
    let initial = config_for(&app, profile);
    match fetch_decks_and_note_types(&initial).await {
        Ok((decks, note_types)) => {
            let mut config = load_config(&app);
            if initial.profile != config.profile || initial.url != config.url || initial.api_key != config.api_key {
                return Err("Profile or Anki connection changed during refresh".into());
            }
            config.available_decks = decks;
            config.available_note_types = note_types;
            state.reachable.store(true, Ordering::Relaxed);
            let hachidori = config.profile == Profile::Ja && app.state::<Hachidori>().use_hachidori();
            update_card_formats(&mut config, hachidori);
            save_config(&app, &config)?;
            Ok(config)
        }
        Err(e) => {
            state.reachable.store(false, Ordering::Relaxed);
            Err(e)
        }
    }
}

fn is_duplicate_error(note_result: &Value) -> bool {
    let can_add = note_result.get("canAdd").and_then(|v| v.as_bool());
    if can_add != Some(false) {
        return false;
    }
    match note_result.get("error").and_then(|v| v.as_str()) {
        Some(err) => err.to_ascii_lowercase().contains("duplicate"),
        None => true,
    }
}

#[tauri::command]
pub async fn anki_check_duplicates(
    app: AppHandle,
    fields: HashMap<String, String>,
    profile: Option<Profile>,
) -> Result<Vec<bool>, String> {
    let mut batch = anki_check_duplicates_batch(app, vec![fields], profile).await?;
    Ok(batch.pop().unwrap_or_default())
}

#[tauri::command]
pub async fn anki_check_duplicates_batch(
    app: AppHandle,
    entries: Vec<HashMap<String, String>>,
    profile: Option<Profile>,
) -> Result<Vec<Vec<bool>>, String> {
    let config = config_for(&app, profile);
    let formats = config.formats(&app);
    let mut results = vec![vec![false; formats.len()]; entries.len()];
    if entries.is_empty() || formats.is_empty() {
        return Ok(results);
    }

    let mut notes: Vec<Value> = Vec::new();
    let mut dedup: HashMap<(String, String, String, String), usize> = HashMap::new();
    let mut targets: Vec<(usize, usize, usize)> = Vec::new();

    for (entry_idx, fields) in entries.iter().enumerate() {
        for (format_idx, format) in formats.iter().enumerate() {
            let (Some(deck), Some(model), Some(first)) = (
                format.selected_deck.clone(),
                format.selected_note_type.clone(),
                first_field(&config, format).cloned(),
            ) else {
                continue;
            };
            let word = duplicate_word(format.field_mappings.get(&first), fields);
            if word.is_empty() {
                continue;
            }
            let key = (deck.clone(), model.clone(), first.clone(), word.clone());
            let note_idx = *dedup.entry(key).or_insert_with(|| {
                let idx = notes.len();
                notes.push(json!({
                    "deckName": deck,
                    "modelName": model,
                    "fields": { first: word },
                    "options": duplicate_options(&config, &deck),
                }));
                idx
            });
            targets.push((entry_idx, format_idx, note_idx));
        }
    }

    if notes.is_empty() {
        return Ok(results);
    }

    match anki_request(
        &config,
        "canAddNotesWithErrorDetail",
        json!({ "notes": notes }),
    )
    .await
    {
        Ok(value) => {
            app.state::<AnkiState>()
                .reachable
                .store(true, Ordering::Relaxed);
            if let Some(arr) = value.as_array() {
                for (entry_idx, format_idx, note_idx) in targets {
                    if let Some(note_result) = arr.get(note_idx) {
                        results[entry_idx][format_idx] = is_duplicate_error(note_result);
                    }
                }
            }
        }
        Err(error) => {
            anki_ping(app).await;
            return Err(error);
        }
    }
    Ok(results)
}

#[tauri::command]
pub async fn anki_mine(
    app: AppHandle,
    content: HashMap<String, String>,
    context: MiningContext,
    slot_index: usize,
) -> Result<bool, String> {
    let config = config_for(&app, context.profile);
    let Some(format) = config.formats(&app).get(slot_index) else {
        return Ok(false);
    };
    let (Some(deck), Some(model)) = (
        format.selected_deck.clone(),
        format.selected_note_type.clone(),
    ) else {
        return Ok(false);
    };
    let sasayaki_cue = context
        .sasayaki_cue_text
        .as_deref()
        .map(|text| library::strip(text).trim().to_owned())
        .filter(|text| !text.is_empty());

    let single_glossaries = parse_single_glossaries(&content);

    let mut fields: HashMap<String, String> = HashMap::new();
    let mut audio_fields: Vec<String> = Vec::new();
    let mut sasayaki_audio_fields: Vec<String> = Vec::new();
    let mut sasayaki_cue_audio_fields: Vec<String> = Vec::new();
    let mut picture_fields: Vec<String> = Vec::new();
    for (field, mapping) in &format.field_mappings {
        if mapping == "{audio}" {
            audio_fields.push(field.clone());
            fields.insert(field.clone(), String::new());
            continue;
        }
        if mapping == "{sasayaki-audio}" {
            sasayaki_audio_fields.push(field.clone());
            fields.insert(field.clone(), String::new());
            continue;
        }
        if mapping == "{sasayaki-cue-audio}" {
            sasayaki_cue_audio_fields.push(field.clone());
            fields.insert(field.clone(), String::new());
            continue;
        }
        if mapping == "{book-cover}" {
            picture_fields.push(field.clone());
            fields.insert(field.clone(), String::new());
            continue;
        }
        let value = RE_HANDLEBAR
            .replace_all(mapping, |caps: &Captures| {
                handlebar_to_value(
                    &app,
                    &config,
                    &caps[0],
                    &context,
                    sasayaki_cue.as_deref(),
                    &content,
                    &single_glossaries,
                )
            })
            .into_owned();
        fields.insert(field.clone(), value);
    }

    if let Some(overrides) = &context.field_overrides {
        let valid_fields: Option<HashSet<&str>> = note_type(&config, format)
            .map(|nt| nt.fields.iter().map(String::as_str).collect());
        for (field, value) in overrides {
            let allowed = valid_fields
                .as_ref()
                .is_none_or(|set| set.contains(field.as_str()));
            if allowed
                && !audio_fields.contains(field)
                && !sasayaki_audio_fields.contains(field)
                && !sasayaki_cue_audio_fields.contains(field)
                && !picture_fields.contains(field)
            {
                fields.insert(field.clone(), value.clone());
            }
        }
    }

    let existing = if config.duplicate_behavior == DuplicateBehavior::Overwrite {
        find_existing_note(&config, format, &deck, &model, &fields).await?
    } else {
        None
    };
    let mut options = duplicate_options(&config, &deck);
    options["allowDuplicate"] = json!(existing.is_some() || config.duplicate_behavior == DuplicateBehavior::Add);

    let mut note = json!({
        "deckName": deck,
        "modelName": model,
        "options": options,
    });

    let mut audio_media: Vec<Value> = Vec::new();

    if !audio_fields.is_empty()
        && let Some(url) = content.get("audio").filter(|u| !u.is_empty())
    {
        let bytes = if let Some((source, file)) = local_audio::file_params(url) {
            local_audio::audio_bytes(&app, &source, &file)
        } else if let Ok(client) = http_client_for(url) {
            match client
                .get(url)
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await
            {
                Ok(resp) => checked_audio_response(resp).await.ok(),
                Err(_) => None,
            }
        } else {
            None
        };
        if let Some(bytes) = bytes {
            let data = base64(&bytes);
            let filename = format!(
                "hoshi_audio_{}.{}",
                sha1_hex(&bytes),
                local_audio::audio_format(&bytes).0
            );
            audio_media.push(json!({ "data": data, "filename": filename, "fields": audio_fields }));
        }
    }

    if sasayaki_cue.is_none() {
        sasayaki_audio_fields.append(&mut sasayaki_cue_audio_fields);
    }
    let want_sentence = !sasayaki_audio_fields.is_empty();
    let want_cue = !sasayaki_cue_audio_fields.is_empty();
    if (want_sentence || want_cue)
        && let (Some(book_id), Some(cue_id)) = (&context.book_id, &context.sasayaki_cue)
    {
        let app_clone = app.clone();
        let book_id = book_id.clone();
        let cue_id = cue_id.clone();
        let sentence = context.sentence.clone();
        let audio_format = context.sasayaki_audio_format;
        let (sentence_audio, cue_audio) = tauri::async_runtime::spawn_blocking(move || {
            sasayaki::cue_sentence_audio(
                &app_clone,
                &book_id,
                &cue_id,
                want_sentence.then_some(sentence.as_str()),
                audio_format,
                want_cue,
            )
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        for (audio_fields, bytes) in [
            (sasayaki_audio_fields, sentence_audio),
            (sasayaki_cue_audio_fields, cue_audio),
        ] {
            let Some(bytes) = bytes else { continue };
            let data = base64(&bytes);
            let extension = match audio_format {
                SasayakiAudioFormat::Mp3 => "mp3",
                SasayakiAudioFormat::Opus => "ogg",
            };
            let filename = format!("hoshi_sasayaki_{}.{extension}", sha1_hex(&bytes));
            audio_media.push(json!({ "data": data, "filename": filename, "fields": audio_fields }));
        }
    }

    if !audio_media.is_empty() {
        note["audio"] = Value::Array(audio_media);
    }

    if !picture_fields.is_empty() {
        let cover = context
            .book_id
            .as_deref()
            .and_then(|book_id| library::cover_path(&app, book_id))
            .and_then(|path| {
                let ext = path.extension()?.to_str()?.to_ascii_lowercase();
                let bytes = fs::read(&path).ok()?;
                Some((path, ext, bytes))
            });
        if let Some((path, ext, bytes)) = cover {
            let filename = format!("hoshi_cover_{}.{ext}", sha1_hex(&bytes));
            if local_anki(&config) {
                let path = path.to_string_lossy();
                note["picture"] =
                    json!([{ "path": path, "filename": filename, "fields": picture_fields }]);
            } else {
                let stored = anki_request(
                    &config,
                    "getMediaFilesNames",
                    json!({ "pattern": filename }),
                )
                .await
                .ok()
                .and_then(|value| Some(!value.as_array()?.is_empty()))
                .unwrap_or(false);
                if stored {
                    let tag = format!("<img src=\"{filename}\">");
                    for field in &picture_fields {
                        fields.insert(field.clone(), tag.clone());
                    }
                } else {
                    let data = base64(&bytes);
                    note["picture"] =
                        json!([{ "data": data, "filename": filename, "fields": picture_fields }]);
                }
            }
        }
    }

    if let Some(media_json) = content.get("dictionaryMedia")
        && let Ok(media_list) = serde_json::from_str::<Vec<DictionaryMedia>>(media_json)
    {
        for media in media_list {
            if !fields.values().any(|value| value.contains(&media.filename)) {
                continue;
            }
            let bytes = dict::media_file(&app, &media.dictionary, &media.path);
            let ext = media.path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
            let filename = format!("hoshi_dict_{}.{ext}", sha1_hex(&bytes));
            for value in fields.values_mut() {
                *value = value.replace(&media.filename, &filename);
            }
            let data = base64(&bytes);
            let _ = anki_request(
                &config,
                "storeMediaFile",
                json!({ "filename": filename, "data": data }),
            )
            .await;
        }
    }

    if existing.is_some() {
        let media_fields: HashSet<&str> = ["audio", "picture"]
            .iter()
            .filter_map(|kind| note.get(kind)?.as_array())
            .flatten()
            .filter_map(|media| media.get("fields")?.as_array())
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let explicit_overrides: HashSet<&str> = context
            .field_overrides
            .as_ref()
            .map(|map| map.keys().map(String::as_str).collect())
            .unwrap_or_default();
        fields.retain(|field, value| {
            !value.is_empty()
                || media_fields.contains(field.as_str())
                || explicit_overrides.contains(field.as_str())
        });
    }

    note["fields"] = json!(fields);

    let tags_template = context.tags_override.as_deref().unwrap_or(&format.tags);
    let tags: Vec<String> = RE_HANDLEBAR
        .replace_all(tags_template, |caps: &Captures| {
            handlebar_to_value(
                &app,
                &config,
                &caps[0],
                &context,
                sasayaki_cue.as_deref(),
                &content,
                &single_glossaries,
            )
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("_")
        })
        .split_whitespace()
        .map(String::from)
        .collect();
    let ok = if let Some(id) = existing {
        note["id"] = json!(id);
        note["tags"] = json!(tags);
        anki_request(&config, "updateNote", json!({ "note": note }))
            .await
            .is_ok()
    } else {
        if !tags.is_empty() {
            note["tags"] = json!(tags);
        }
        anki_request(&config, "addNote", json!({ "note": note }))
            .await
            .is_ok()
    };
    if ok && config.force_sync {
        let _ = anki_request(&config, "sync", Value::Null).await;
    }
    Ok(ok)
}

#[tauri::command]
pub async fn anki_show_notes(
    app: AppHandle, fields: HashMap<String, String>, slot_index: usize, profile: Option<Profile>,
) {
    let config = config_for(&app, profile);
    let Some(format) = config.formats(&app).get(slot_index) else {
        return;
    };
    let (Some(deck), Some(model), Some(first)) = (
        format.selected_deck.clone(),
        format.selected_note_type.clone(),
        first_field(&config, format).cloned(),
    ) else {
        return;
    };
    let word = duplicate_word(format.field_mappings.get(&first), &fields);
    if word.is_empty() {
        return;
    }
    let query = duplicate_query(&config, &deck, &model, &first, &word);
    let _ = anki_request(&config, "guiBrowse", json!({ "query": query })).await;
}

fn duplicate_word(mapping: Option<&String>, fields: &HashMap<String, String>) -> String {
    let Some(mapping) = mapping else { return String::new() };
    let mut complete = true;
    let value = RE_HANDLEBAR.replace_all(mapping, |caps: &Captures| {
        let field = fields.get(&caps[0]);
        complete &= field.is_some();
        field.map(String::as_str).unwrap_or_default()
    });
    if complete { value.into_owned() } else { String::new() }
}

fn duplicate_query(
    config: &AnkiConfig,
    deck: &str,
    model: &str,
    first: &str,
    word: &str,
) -> String {
    let escaped = word.replace('"', "");
    let mut search = vec![format!("\"{first}:{escaped}\"")];
    if !config.check_all_models {
        search.push(format!("\"note:{model}\""));
    }
    match config.duplicate_scope {
        DuplicateScope::Collection => {}
        DuplicateScope::Deck => search.push(format!("\"deck:{deck}\"")),
        DuplicateScope::Deckroot => {
            let root = deck.split("::").next().unwrap_or(deck);
            search.push(format!("\"deck:{root}\""));
        }
    }
    search.join(" ")
}

async fn find_existing_note(
    config: &AnkiConfig,
    format: &AnkiCardFormat,
    deck: &str,
    model: &str,
    fields: &HashMap<String, String>,
) -> Result<Option<u64>, String> {
    let first = first_field(config, format).ok_or(UNSAFE_OVERWRITE)?;
    let word = fields.get(first).filter(|word| !word.trim().is_empty()).ok_or(UNSAFE_OVERWRITE)?;
    let query = duplicate_query(config, deck, model, first, word);
    let ids: Vec<u64> = parse_result(anki_request(config, "findNotes", json!({ "query": query })).await?)?;
    if ids.is_empty() {
        return Ok(None);
    }
    let notes = anki_request(config, "notesInfo", json!({ "notes": ids })).await?;
    unique_candidate(&ids, &notes, model, first, word).map(Some)
}

const UNSAFE_OVERWRITE: &str = "Could not identify a unique note of the requested type";

fn unique_candidate(
    ids: &[u64], notes: &Value, model: &str, first: &str, word: &str,
) -> Result<u64, String> {
    let mut pending: HashSet<_> = ids.iter().copied().collect();
    let mut candidate = None;
    for note in notes.as_array().ok_or(UNSAFE_OVERWRITE)? {
        let id = note["noteId"].as_u64().ok_or(UNSAFE_OVERWRITE)?;
        if !pending.remove(&id) {
            return Err(UNSAFE_OVERWRITE.into());
        }
        if note["modelName"].as_str().ok_or(UNSAFE_OVERWRITE)? == model
            && note["fields"][first]["value"].as_str().ok_or(UNSAFE_OVERWRITE)? == word
            && candidate.replace(id).is_some()
        {
            return Err(UNSAFE_OVERWRITE.into());
        }
    }
    candidate.filter(|_| pending.is_empty()).ok_or_else(|| UNSAFE_OVERWRITE.into())
}

fn sha1_hex(bytes: &[u8]) -> String {
    Sha1::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::TestRoot;

    #[test]
    fn profile_survives_ipc_and_old_payloads_default_safely() {
        let mut config: AnkiConfig = serde_json::from_value(json!({})).unwrap();
        assert_eq!(config.profile, Profile::Ja);
        config.profile = Profile::En;
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["profile"], "en");
        let ctx: MiningContext = serde_json::from_value(json).unwrap();
        assert_eq!(ctx.profile, Some(Profile::En));
        assert_eq!(serde_json::from_value::<MiningContext>(json!({})).unwrap().profile, None);
    }

    #[test]
    fn overwrite_requires_exactly_one_verified_model_and_field() {
        let note = |id, model, word| json!({
            "noteId":id, "modelName":model, "fields":{"Expression":{"value":word}}
        });
        let ja = note(1, "Lapis", "AI");
        let en = note(2, "Lapis-EN", "AI");
        let pick = |notes: Value| unique_candidate(&[1,2], &notes, "Lapis-EN", "Expression", "AI");
        assert_eq!(pick(json!([en, ja])), Ok(2));
        assert!(pick(json!([ja, note(2,"Lapis","AI")])).is_err());
        assert!(pick(json!([ja, note(2,"Lapis-EN","AIs")])).is_err());
        assert!(pick(json!([note(1,"Lapis-EN","AI"), en])).is_err());
        assert!(pick(json!([en])).is_err());
        assert!(pick(json!([en, en])).is_err());
        assert!(pick(json!([en, {}])).is_err());
    }

    #[test]
    fn compound_duplicate_mapping_matches_mining() {
        let fields = HashMap::from([
            ("{expression}".into(), "cat".into()), ("{reading}".into(), "kat".into()),
            ("{ipa}".into(), "/kæt/".into()),
        ]);
        let expand = |s: &str| duplicate_word(Some(&s.to_owned()), &fields);
        assert_eq!(expand("{expression} ({reading})"), "cat (kat)");
        assert_eq!(expand("{ipa}"), "/kæt/");
        assert_eq!(expand("{expression} {unknown}"), "");
    }

    #[tokio::test]
    async fn audio_rejects_http_errors_empty_bodies_and_html() {
        let response = |code, mime: &str, body: &'static str| tauri::http::Response::builder()
            .status(code).header("Content-Type", mime).body(body).unwrap().into();
        for resp in [
            response(404, "audio/mpeg", "missing"), response(200, "audio/mpeg", ""),
            response(200, "Text/Html; charset=utf-8", "error"),
            response(200, "audio/mpeg", "  <HTML>"),
            response(200, "audio/mpeg", "\u{feff} <!DOCTYPE html>"),
        ] {
            assert!(checked_audio_response(resp).await.is_err());
        }
        assert_eq!(checked_audio_response(response(200, "audio/mpeg", "ID3")).await.unwrap(), b"ID3");
        assert!(checked_audio_response(response(200, "application/json", "{}")).await.is_ok());
    }

    #[test]
    fn connection_and_audio_are_shared_but_cards_are_not() {
        let root=TestRoot::new();
        let ja_path=Profile::Ja.anki_config(&root.0);
        profiles::save(&ja_path,&json!({
            "url":"http://127.0.0.1:8766","apiKey":"key","localAudioPath":"japanese_english_audio.db",
            "enableLocalAudio":true,"audioVolume":0.5,"audioEnableAutoplay":true,
            "audioSources":[{"name":"Local","url":"local-audio://","isEnabled":true}],
            "cardFormats":[{"id":"ja","name":"日本語","selectedDeck":"日本語","selectedNoteType":"Lapis"}],
            "unknownBackupField":42
        })).unwrap();
        let mut en=read_settings(&root.0,Profile::En);
        assert!(en.card_formats.is_empty());
        assert_eq!(en.url.as_deref(),Some("http://127.0.0.1:8766"));
        assert_eq!(en.api_key.as_deref(),Some("key"));
        assert_eq!(en.audio_volume,0.5);
        assert!(en.enable_local_audio && en.audio_enable_autoplay && en.audio_sources[0].is_enabled);
        assert_eq!(en.local_audio_path.as_deref(),Some("japanese_english_audio.db"));
        en.available_decks.push("English".into());
        en.available_note_types=vec![NoteType{name:"Lapis".into(),fields:vec![]},
            NoteType{name:"Lapis-EN".into(),fields:vec!["Expression".into(),"ExpressionReading".into()]}];
        update_card_formats(&mut en,false);
        en.url=Some("http://127.0.0.1:8765".into());
        en.api_key=None;
        en.audio_volume=0.75;
        write_settings(&root.0,&en).unwrap();
        let mut ja=read_settings(&root.0,Profile::Ja);
        assert_eq!(ja.card_formats[0].selected_deck.as_deref(),Some("日本語"));
        assert_eq!(ja.url,en.url);
        assert!(ja.api_key.is_none());
        assert_eq!(ja.audio_volume,0.75);
        assert_eq!(library::read_json::<Value>(&ja_path).unwrap()["unknownBackupField"],42);
        let local=library::read_json::<Value>(&Profile::En.anki_config(&root.0)).unwrap();
        assert!(SHARED.iter().all(|key|local.get(*key).is_none()));
        ja.local_audio_path=None;
        write_settings(&root.0,&ja).unwrap();
        let en=read_settings(&root.0,Profile::En);
        assert!(en.local_audio_path.is_none());
        assert_eq!(en.card_formats[0].selected_deck.as_deref(),Some("English"));
        assert_eq!(en.card_formats[0].selected_note_type.as_deref(),Some("Lapis-EN"));
        assert_eq!(en.card_formats[0].field_mappings["ExpressionReading"],"{ipa}");
    }

    #[test]
    fn lapis_en_is_separate_from_japanese_templates(){
        let fields:HashMap<_,_>=field_template(Profile::En, "Lapis-EN").unwrap().into_iter().collect();
        assert_eq!(fields.len(),14);
        for name in ["Lapis", "Lapis-EN custom"] {
            assert_eq!(field_template(Profile::En, name), field_template(Profile::En, "Lapis-EN"));
        }
        assert!(field_template(Profile::Ja, "Lapis-EN").is_none());
        assert!(field_template(Profile::Ja, "Senren").is_some());
        assert_eq!(fields["ExpressionFurigana"],"");
        assert_eq!(fields["ExpressionReading"],"{ipa}");
        assert_eq!(fields["ShortSentence"],"{short-sentence}");
        assert_eq!(fields["SelectionText"],"{popup-selection-text}");
        assert_eq!(fields["SentenceAudio"],"{sasayaki-audio}");
        assert_eq!(fields["Picture"],"{book-cover}");
        assert!(!fields.contains_key("PitchPosition"));
        for name in ["Lapis","Kiku"] {
            let ja:HashMap<_,_>=field_template(Profile::Ja, name).unwrap().into_iter().collect();
            assert_eq!(ja["ExpressionReading"],"{reading}");
            assert_eq!(ja["ExpressionFurigana"],"{furigana-plain}");
            assert_eq!(ja["PitchPosition"],"{pitch-accent-positions}");
            assert!(!ja.contains_key("ShortSentence"));
        }
    }

    #[test]
    fn ipa_and_sense_priority_and_legacy_payload(){
        let mut content=HashMap::from([("reading".into(),"fallback".into()),("popupSelectionText".into(),"selection".into())]);
        let ctx:MiningContext=serde_json::from_value(json!({
            "pitches":[{"transcriptions":[" /a/ ",""]},{"transcriptions":["/a/","/b/"]}],
            "selectedSense":"<i>sense</i>"
        })).unwrap();
        assert_eq!(ipa(&ctx,&content,||panic!()),"/a/, /b/");
        assert_eq!(selected_sense(&ctx,&content,||panic!()),"<i>sense</i>");
        let legacy:MiningContext=serde_json::from_value(json!({})).unwrap();
        assert_eq!(ipa(&legacy,&content,||vec!["/ipa/".into()]),"/ipa/");
        assert_eq!(ipa(&legacy,&content,Vec::new),"fallback");
        assert_eq!(selected_sense(&legacy,&content,||panic!()),"selection");
        content.clear();
        assert_eq!(ipa(&legacy,&content,Vec::new),"");
        assert_eq!(selected_sense(&legacy,&content,||"first".to_owned()),"first");
    }

    #[test]
    fn loopback_urls_bypass_proxy() {
        assert!(is_loopback_url("http://127.0.0.1:8765"));
        assert!(is_loopback_url("http://127.0.0.1:8766"));
        assert!(is_loopback_url("http://127.0.1.1:5050/audio.mp3"));
        assert!(is_loopback_url("http://localhost:8765"));
        assert!(is_loopback_url("http://LOCALHOST:5050/"));
        assert!(is_loopback_url("http://[::1]:8765"));
        assert!(!is_loopback_url("https://huggingface.co/Oxydlate/Nakuru"));
        assert!(!is_loopback_url("http://192.168.1.20:8765"));
        assert!(!is_loopback_url("not a url"));
    }
}
