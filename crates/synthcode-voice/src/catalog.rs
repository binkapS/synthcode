//! Browsable catalog for `gradium/phonon-voices` (Apache-2.0).
//! Default voice: `Zoey` (English US, Female).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const DEFAULT_VOICE_ID: &str = "Zoey";
pub const PHONON_VOICES_REPO: &str = "gradium/phonon-voices";
pub const PHONON_MODEL_REPO: &str = "gradium/phonon-31m-en";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceGroup {
    Us,
    Uk,
    Character,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceGender {
    Female,
    Male,
    Character,
    Unspecified,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceEntry {
    pub id: String,
    pub lang: String,
    pub group: VoiceGroup,
    pub gender: VoiceGender,
    pub cached: bool,
    pub safetensors_file: Option<String>,
}

/// Built-in static index of English voices from `gradium/phonon-voices` so browsing
/// works offline without hitting Hugging Face.
pub fn builtin_voices() -> Vec<VoiceEntry> {
    let mut out = Vec::new();
    let mut push = |id: &str, group: VoiceGroup, gender: VoiceGender| {
        out.push(VoiceEntry {
            id: id.to_string(),
            lang: "en".to_string(),
            group,
            gender,
            cached: false,
            safetensors_file: Some(format!("{id}.safetensors")),
        });
    };

    // English (US) — Female
    for name in ["Zoey", "Juniper", "Everly", "Harper", "Hadley", "Delia"] {
        push(name, VoiceGroup::Us, VoiceGender::Female);
    }
    // English (US) — Male
    for name in ["Easton", "Micah", "Trevor", "Russell", "Preston", "Miles"] {
        push(name, VoiceGroup::Us, VoiceGender::Male);
    }
    // English (UK) — Female
    for name in [
        "Maeve",
        "Freya",
        "Pippa",
        "Elodie-Rose",
        "Imogen",
        "Lottie",
        "Bryony",
    ] {
        push(name, VoiceGroup::Uk, VoiceGender::Female);
    }
    // English (UK) — Male
    for name in ["Alfie", "Hugh", "Edwin", "Spencer", "Toby", "Teddy"] {
        push(name, VoiceGroup::Uk, VoiceGender::Male);
    }
    // English Character Voices
    for name in [
        "Azgorath",
        "Captain Silas Blackwater",
        "Fairy Godmother",
        "Fennick the Young Elf",
        "Grub the Ogre",
        "Master Aldric",
        "Morwenna of the Deep",
        "Old Mortlake",
        "Sir Bramwell",
        "The Snow Queen",
        "The Thing Under the Stairs",
        "Vyrmathrax the Ancient",
    ] {
        push(name, VoiceGroup::Character, VoiceGender::Character);
    }

    out
}

/// Returns built-in catalog merged with any custom `.safetensors` files in `voices_dir`,
/// marking entries whose files exist locally as `cached = true` (resolving hashed filenames
/// via `voices.jsonl` when present).
pub fn list_catalog(voices_dir: &Path) -> Vec<VoiceEntry> {
    let manifest_jsonl = fs::read_to_string(voices_dir.join("voices.jsonl")).ok();
    let mut known_files = std::collections::HashSet::new();
    let mut entries = builtin_voices();

    for entry in &mut entries {
        if let Some(jsonl) = &manifest_jsonl
            && let Some(m) = crate::download::resolve_voice_in_manifest(jsonl, &entry.id)
            && let Some(local_name) = Path::new(&m.filename).file_name().and_then(|s| s.to_str())
        {
            entry.safetensors_file = Some(local_name.to_string());
            entry.cached = voices_dir.join(local_name).exists();
            if entry.cached {
                known_files.insert(local_name.to_string());
            }
            continue;
        }
        if let Some(fname) = &entry.safetensors_file {
            entry.cached = voices_dir.join(fname).exists();
            if entry.cached {
                known_files.insert(fname.clone());
            }
        }
    }

    if let Ok(rd) = fs::read_dir(voices_dir) {
        for item in rd.flatten() {
            let path = item.path();
            if path.extension().and_then(|s| s.to_str()) != Some("safetensors") {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if known_files.contains(fname) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if entries.iter().any(|e| e.id.eq_ignore_ascii_case(stem)) {
                continue;
            }
            entries.push(VoiceEntry {
                id: stem.to_string(),
                lang: "en".to_string(),
                group: VoiceGroup::Custom,
                gender: VoiceGender::Unspecified,
                cached: true,
                safetensors_file: Some(fname.to_string()),
            });
        }
    }

    entries
}

pub fn find_voice(voices_dir: &Path, name: &str) -> Option<VoiceEntry> {
    list_catalog(voices_dir)
        .into_iter()
        .find(|v| v.id.eq_ignore_ascii_case(name))
}

pub fn filter_catalog(
    entries: &[VoiceEntry],
    group: Option<VoiceGroup>,
    query: Option<&str>,
) -> Vec<VoiceEntry> {
    let q = query.map(|s| s.to_ascii_lowercase());
    entries
        .iter()
        .filter(|e| group.is_none_or(|g| e.group == g))
        .filter(|e| {
            q.as_deref()
                .is_none_or(|needle| e.id.to_ascii_lowercase().contains(needle))
        })
        .cloned()
        .collect()
}
