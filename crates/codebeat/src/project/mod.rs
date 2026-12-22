//! Project YAML parsing and static validation.

mod model;
mod validate;

pub use model::{
    Clip, Follow, Mixer, NamedMap, NoteItem, Notes, ParamRef, Project, Quantize, Scene, Session,
    Sizzle, SpannedExt, Subdiv, Track,
};
pub use validate::validate_project;

use crate::diagnostic::{Diagnostic, Severity, Span};
use serde_saphyr::{Error as YamlError, Location};

/// Result of parsing and validating a project source document.
#[derive(Debug)]
pub struct ValidationResult {
    /// Present when parsing produced a typed model, even if semantic validation failed.
    pub project: Option<Project>,
    pub diagnostics: Vec<Diagnostic>,
}

impl ValidationResult {
    pub fn is_valid(&self) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
    }
}

/// Parse a project YAML document into the typed model.
pub fn parse_project(source: &str) -> Result<Project, Diagnostic> {
    serde_saphyr::from_str::<Project>(source).map_err(|error| parse_diagnostic(&error))
}

/// Parse and statically validate a project source document.
pub fn validate_str(source: &str) -> ValidationResult {
    match parse_project(source) {
        Ok(project) => {
            let diagnostics = validate_project(&project);
            ValidationResult {
                project: Some(project),
                diagnostics,
            }
        }
        Err(diagnostic) => ValidationResult {
            project: None,
            diagnostics: vec![diagnostic],
        },
    }
}

fn parse_diagnostic(error: &YamlError) -> Diagnostic {
    let message = clean_error_message(error);
    let span = error.location().and_then(location_span);
    Diagnostic::error("project.parse", message, span)
}

fn location_span(location: Location) -> Option<Span> {
    let span = location.span();
    let start = span.byte_offset()? as usize;
    let len = span.byte_len()? as usize;
    Some(Span::new(start, start.saturating_add(len)))
}

fn clean_error_message(error: &YamlError) -> String {
    let inner = match error {
        YamlError::WithSnippet { error, .. } => error.as_ref(),
        other => other,
    };

    match inner {
        YamlError::DuplicateMappingKey { key, .. } => match key {
            Some(key) => format!("duplicate mapping key `{key}`"),
            None => "duplicate mapping key".to_owned(),
        },
        YamlError::SerdeMissingField { field, .. } => {
            format!("missing required field `{field}`")
        }
        YamlError::SerdeUnknownField {
            field, expected, ..
        } => {
            let expected = expected
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("unknown field `{field}`; expected one of {expected}")
        }
        YamlError::SerdeUnknownVariant {
            variant, expected, ..
        } => {
            let expected = expected
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("unknown value `{variant}`; expected one of {expected}")
        }
        YamlError::SerdeInvalidType {
            unexpected,
            expected,
            ..
        } => format!("invalid type: found {unexpected}, expected {expected}"),
        YamlError::SerdeInvalidValue {
            unexpected,
            expected,
            ..
        } => format!("invalid value `{unexpected}`; expected {expected}"),
        YamlError::NonFiniteFloat { value, .. } => {
            format!("non-finite number `{value}` is not allowed")
        }
        YamlError::Unexpected { expected, .. } => {
            format!("unexpected YAML value; expected {expected}")
        }
        YamlError::Message { msg, .. }
        | YamlError::ExternalMessage { msg, .. }
        | YamlError::HookError { msg, .. } => msg.clone(),
        _ => {
            let rendered = error.render_with_options(serde_saphyr::render_options! {
                snippets: serde_saphyr::SnippetMode::Off,
            });
            rendered
                .rsplit_once(" at line ")
                .map_or(rendered.clone(), |(message, _)| message.to_owned())
        }
    }
}

/// Return a short human-readable label for a parse error without a snippet.
pub fn parse_error_message(error: &YamlError) -> String {
    clean_error_message(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::{LspPosition, byte_span_to_lsp};
    use crate::project::model::Sizzle;

    const VALID: &str = r#"
session:
  cps: 0.5625
  quantize: 1 cycle
  autoplay: true
  start: intro

mixer:
  master_gain: 1.0
  master_mute: false

tracks:
  drums:
    plugin: /usr/lib/clap/example.clap
    gain: 0.9
    pan: 0.0
    mute: false
    aliases:
      cutoff: filter/1/cutoff
    params:
      cutoff: 0.35
  bass:
    plugin: /usr/lib/clap/Surge XT.clap
    plugin_id: com.example.bass
    patch: patches/acid-bass
    aliases:
      cutoff: /A Filters//A Filter 1 Cutoff
      resonance: 8095466
    params:
      resonance: 0.7

clips:
  kick:
    track: drums
    notes: C1
    pattern: 'x-x-x-x-'
    subdiv: 8n
    accent: 'x--x'
    amp: 100
    accentLow: 50
    cycles: 1
  perc:
    track: drums
    notes: [C1, C1, E1, [G1, B1]]
    pattern: 'x-x-x-x-'
    subdiv: 16n
    sizzle: rampUp
    sizzleReps: 4
    randomNotes: 'C5 E5'
    cycles: 2
  acid:
    track: bass
    notes: 'C1 E1 G1 C2'
    pattern: 'x_x_x_x_'
    subdiv: 8n
    shuffle: true
    seed: 7
    cycles: 4

scenes:
  intro:
    key: i
    clips:
      drums: [kick]
    follow: { after: 8, next: build }
  build:
    key: b
    clips:
      drums: [kick, perc]
      bass: [acid]
    follow: { after: 8, next: self }
"#;

    #[test]
    fn parses_valid_project_with_spans() {
        let result = validate_str(VALID);
        assert!(result.is_valid(), "{:?}", result.diagnostics);
        let project = result.project.expect("project model");
        assert_eq!(project.tracks.len(), 2);
        assert_eq!(project.clips.len(), 3);
        assert_eq!(project.scenes.len(), 2);
        assert_eq!(project.session.value.quantize.value, Quantize::OneCycle);
        assert_eq!(
            project.clips.get("perc").unwrap().value.subdiv.value,
            Subdiv::Sixteenth
        );
        assert_eq!(
            project
                .clips
                .get("perc")
                .unwrap()
                .value
                .sizzle
                .as_ref()
                .unwrap()
                .value,
            Sizzle::RampUp
        );
        assert!(project.clips.get("kick").unwrap().byte_span().is_some());
    }

    #[test]
    fn reports_unknown_references_with_spans() {
        let source = VALID
            .replace("track: drums", "track: missing_track")
            .replace("start: intro", "start: nope")
            .replace("drums: [kick]", "drums: [missing_clip]")
            .replace("next: build", "next: missing_scene");
        let result = validate_str(&source);
        assert!(!result.is_valid());
        let messages: Vec<_> = result
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("unknown scene `nope`")),
            "{messages:#?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("unknown track `missing_track`")),
            "{messages:#?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("unknown clip `missing_clip`")),
            "{messages:#?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("unknown scene `missing_scene`")),
            "{messages:#?}"
        );
        assert!(
            result
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.span.is_some())
        );
    }

    #[test]
    fn reports_scene_clip_track_mismatch() {
        let source = VALID.replace("drums: [kick]", "drums: [acid]");
        let result = validate_str(&source);
        assert!(!result.is_valid());
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("belongs to track `bass`"))
        );
    }

    #[test]
    fn duplicate_mapping_key_is_a_spanned_diagnostic() {
        let source = format!("{VALID}\nscenes:\n  intro:\n    clips: {{}}\n");
        // The duplicate `scenes` key is at top level.
        let result = validate_str(&source);
        assert!(!result.is_valid());
        let diagnostic = &result.diagnostics[0];
        assert!(
            diagnostic
                .message
                .contains("duplicate mapping key `scenes`")
        );
        assert!(diagnostic.span.is_some());
    }

    #[test]
    fn duplicate_track_name_is_a_spanned_diagnostic() {
        let source = VALID.replace(
            "  bass:\n",
            "  drums:\n    plugin: /usr/lib/clap/other.clap\n  bass:\n",
        );
        let result = validate_str(&source);
        assert!(!result.is_valid());
        assert!(
            result.diagnostics[0]
                .message
                .contains("duplicate mapping key `drums`")
        );
        assert!(result.diagnostics[0].span.is_some());
    }

    #[test]
    fn missing_required_field_is_a_diagnostic() {
        let source = VALID.replace("    plugin: /usr/lib/clap/example.clap\n", "");
        let result = validate_str(&source);
        assert!(!result.is_valid());
        assert!(
            result.diagnostics.iter().any(|diagnostic| diagnostic
                .message
                .contains("missing required field `plugin`")),
            "{:?}",
            result.diagnostics
        );
    }

    #[test]
    fn unknown_field_is_rejected() {
        let source = VALID.replace("  cps: 0.5625", "  cps: 0.5625\n  bogus: 1");
        let result = validate_str(&source);
        assert!(!result.is_valid());
        assert!(
            result.diagnostics[0]
                .message
                .contains("unknown field `bogus`")
        );
        assert!(result.diagnostics[0].span.is_some());
    }

    #[test]
    fn invalid_values_are_reported_with_spans() {
        let source = VALID
            .replace("cps: 0.5625", "cps: 0")
            .replace("gain: 0.9", "gain: -1")
            .replace("pan: 0.0", "pan: 2.0")
            .replace("cycles: 1", "cycles: 0")
            .replace("key: i", "key: intro");
        let result = validate_str(&source);
        assert!(!result.is_valid());
        let messages: Vec<_> = result
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert!(messages.iter().any(|m| m.contains("session.cps")));
        assert!(messages.iter().any(|m| m.contains("gain")));
        assert!(messages.iter().any(|m| m.contains("pan")));
        assert!(messages.iter().any(|m| m.contains("cycles")));
        assert!(messages.iter().any(|m| m.contains("key")));
    }

    #[test]
    fn syntax_error_produces_a_span() {
        let source = "session:\n  cps: [unterminated\n";
        let result = validate_str(source);
        assert!(!result.is_valid());
        assert_eq!(result.diagnostics.len(), 1);
        assert!(result.diagnostics[0].span.is_some());
    }

    #[test]
    fn span_conversion_for_lsp_uses_utf16() {
        let source = "é: value\n";
        let span = Span::new(0, "é".len());
        let range = byte_span_to_lsp(source, span);
        assert_eq!(
            range.start,
            LspPosition {
                line: 0,
                character: 0
            }
        );
        assert_eq!(
            range.end,
            LspPosition {
                line: 0,
                character: 1
            }
        );
    }
}
