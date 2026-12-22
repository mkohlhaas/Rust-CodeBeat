//! Typed project model with byte spans preserved from the YAML source.

use crate::diagnostic::Span;
use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_saphyr::{Location, Spanned};
use std::fmt;

fn unspanned<T>(value: T) -> Spanned<T> {
    Spanned::new(value, Location::UNKNOWN, Location::UNKNOWN)
}

/// Convenience extension for reading the byte range of a parsed YAML value.
pub trait SpannedExt {
    fn byte_span(&self) -> Option<Span>;
}

impl<T> SpannedExt for Spanned<T> {
    fn byte_span(&self) -> Option<Span> {
        let span = self.referenced.span();
        let start = span.byte_offset()? as usize;
        let len = span.byte_len()? as usize;
        Some(Span::new(start, start.saturating_add(len)))
    }
}

/// A named YAML mapping that preserves the source span of every key and value.
#[derive(Debug, Clone)]
pub struct NamedMap<T> {
    entries: Vec<(Spanned<String>, Spanned<T>)>,
}

impl<T> Default for NamedMap<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T> NamedMap<T> {
    pub fn entries(&self) -> &[(Spanned<String>, Spanned<T>)] {
        &self.entries
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Spanned<String>, &Spanned<T>)> {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    pub fn get(&self, name: &str) -> Option<&Spanned<T>> {
        self.entries
            .iter()
            .find_map(|(key, value)| (key.value == name).then_some(value))
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

impl<'de, T> Deserialize<'de> for NamedMap<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NamedMapVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T> Visitor<'de> for NamedMapVisitor<T>
        where
            T: Deserialize<'de>,
        {
            type Value = NamedMap<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a YAML mapping")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = Vec::new();
                while let Some(key) = map.next_key::<Spanned<String>>()? {
                    let value = map.next_value::<Spanned<T>>()?;
                    entries.push((key, value));
                }
                Ok(NamedMap { entries })
            }
        }

        deserializer.deserialize_map(NamedMapVisitor(std::marker::PhantomData))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub session: Spanned<Session>,
    #[serde(default)]
    pub mixer: Option<Spanned<Mixer>>,
    pub tracks: NamedMap<Track>,
    pub clips: NamedMap<Clip>,
    pub scenes: NamedMap<Scene>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub cps: Spanned<f64>,
    #[serde(default = "default_quantize")]
    pub quantize: Spanned<Quantize>,
    #[serde(default = "default_true")]
    pub autoplay: Spanned<bool>,
    pub start: Option<Spanned<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Quantize {
    #[serde(rename = "none")]
    None,
    #[serde(rename = "1/4")]
    Quarter,
    #[serde(rename = "1 cycle")]
    OneCycle,
    #[serde(rename = "4 cycles")]
    FourCycles,
}

fn default_quantize() -> Spanned<Quantize> {
    unspanned(Quantize::OneCycle)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mixer {
    #[serde(default = "default_gain")]
    pub master_gain: Spanned<f32>,
    #[serde(default = "default_false")]
    pub master_mute: Spanned<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    pub plugin: Spanned<String>,
    #[serde(default)]
    pub plugin_id: Option<Spanned<String>>,
    #[serde(default)]
    pub patch: Option<Spanned<String>>,
    #[serde(default = "default_gain")]
    pub gain: Spanned<f32>,
    #[serde(default = "default_pan")]
    pub pan: Spanned<f32>,
    #[serde(default = "default_false")]
    pub mute: Spanned<bool>,
    #[serde(default)]
    pub aliases: NamedMap<ParamRef>,
    #[serde(default)]
    pub params: NamedMap<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamRef {
    Id(u32),
    Path(String),
}

impl<'de> Deserialize<'de> for ParamRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ParamRefVisitor;

        impl Visitor<'_> for ParamRefVisitor {
            type Value = ParamRef;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a numeric CLAP parameter ID or a parameter path string")
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                let id = u32::try_from(value)
                    .map_err(|_| E::custom(format!("parameter ID {value} does not fit in u32")))?;
                Ok(ParamRef::Id(id))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                let id = u32::try_from(value)
                    .map_err(|_| E::custom(format!("parameter ID {value} is out of range")))?;
                Ok(ParamRef::Id(id))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(ParamRef::Path(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(ParamRef::Path(value))
            }
        }

        deserializer.deserialize_any(ParamRefVisitor)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub track: Spanned<String>,
    pub notes: Spanned<Notes>,
    pub pattern: Spanned<String>,
    #[serde(default = "default_subdiv")]
    pub subdiv: Spanned<Subdiv>,
    #[serde(default = "default_false")]
    pub shuffle: Spanned<bool>,
    #[serde(default)]
    pub sizzle: Option<Spanned<Sizzle>>,
    #[serde(default, rename = "sizzleReps")]
    pub sizzle_reps: Option<Spanned<u32>>,
    #[serde(default)]
    pub accent: Option<Spanned<String>>,
    #[serde(default)]
    pub amp: Option<Spanned<f64>>,
    #[serde(default, rename = "accentLow")]
    pub accent_low: Option<Spanned<f64>>,
    #[serde(default = "default_cycles")]
    pub cycles: Spanned<u32>,
    #[serde(default, rename = "randomNotes")]
    pub random_notes: Option<Spanned<Notes>>,
    #[serde(default)]
    pub seed: Option<Spanned<u64>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Subdiv {
    #[serde(rename = "1m")]
    Measure1,
    #[serde(rename = "2m")]
    Measure2,
    #[serde(rename = "3m")]
    Measure3,
    #[serde(rename = "4m")]
    Measure4,
    #[serde(rename = "1n")]
    Whole,
    #[serde(rename = "2n")]
    Half,
    #[serde(rename = "4n")]
    Quarter,
    #[serde(rename = "8n")]
    Eighth,
    #[serde(rename = "16n")]
    Sixteenth,
}

fn default_subdiv() -> Spanned<Subdiv> {
    unspanned(Subdiv::Quarter)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sizzle {
    True,
    Sin,
    Cos,
    RampUp,
    RampDown,
}

impl<'de> Deserialize<'de> for Sizzle {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SizzleVisitor;

        impl Visitor<'_> for SizzleVisitor {
            type Value = Sizzle;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("one of true, sin, cos, rampUp, rampDown")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                if value {
                    Ok(Sizzle::True)
                } else {
                    Err(E::custom(
                        "sizzle must be true or one of sin, cos, rampUp, rampDown",
                    ))
                }
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match value {
                    "true" => Ok(Sizzle::True),
                    "sin" => Ok(Sizzle::Sin),
                    "cos" => Ok(Sizzle::Cos),
                    "rampUp" => Ok(Sizzle::RampUp),
                    "rampDown" => Ok(Sizzle::RampDown),
                    other => Err(E::custom(format!(
                        "invalid sizzle value `{other}`; expected true, sin, cos, rampUp, or rampDown"
                    ))),
                }
            }
        }

        deserializer.deserialize_any(SizzleVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notes {
    Text(String),
    List(Vec<Spanned<NoteItem>>),
}

impl Notes {
    pub fn is_empty(&self) -> bool {
        match self {
            Notes::Text(text) => text.trim().is_empty(),
            Notes::List(items) => items.is_empty(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteItem {
    Note(String),
    Chord(Vec<Spanned<String>>),
}

impl<'de> Deserialize<'de> for Notes {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NotesVisitor;

        impl<'de> Visitor<'de> for NotesVisitor {
            type Value = Notes;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a note string or a sequence of notes/chords")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(Notes::Text(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(Notes::Text(value))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<Spanned<NoteItem>>()? {
                    items.push(item);
                }
                Ok(Notes::List(items))
            }
        }

        deserializer.deserialize_any(NotesVisitor)
    }
}

impl<'de> Deserialize<'de> for NoteItem {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NoteItemVisitor;

        impl<'de> Visitor<'de> for NoteItemVisitor {
            type Value = NoteItem;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a note name or a sequence of chord note names")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(NoteItem::Note(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(NoteItem::Note(value))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut notes = Vec::new();
                while let Some(note) = seq.next_element::<Spanned<String>>()? {
                    notes.push(note);
                }
                Ok(NoteItem::Chord(notes))
            }
        }

        deserializer.deserialize_any(NoteItemVisitor)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub key: Option<Spanned<String>>,
    pub clips: NamedMap<Vec<Spanned<String>>>,
    pub follow: Option<Spanned<Follow>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Follow {
    pub after: Spanned<u32>,
    pub next: Spanned<String>,
}

fn default_true() -> Spanned<bool> {
    unspanned(true)
}

fn default_false() -> Spanned<bool> {
    unspanned(false)
}

fn default_gain() -> Spanned<f32> {
    unspanned(1.0)
}

fn default_pan() -> Spanned<f32> {
    unspanned(0.0)
}

fn default_cycles() -> Spanned<u32> {
    unspanned(1)
}
