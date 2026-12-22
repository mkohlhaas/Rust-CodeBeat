use crate::diagnostic::Diagnostic;
use crate::project::model::{Notes, Project, SpannedExt};
use serde_saphyr::Spanned;

pub fn validate_project(project: &Project) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();

    validate_session(project, &mut diagnostics);
    validate_mixer(project, &mut diagnostics);
    validate_tracks(project, &mut diagnostics);
    validate_clips(project, &mut diagnostics);
    validate_scenes(project, &mut diagnostics);

    diagnostics.sort_by(|left, right| {
        let left_start = left.span.map_or(usize::MAX, |span| span.start);
        let right_start = right.span.map_or(usize::MAX, |span| span.start);
        left_start
            .cmp(&right_start)
            .then_with(|| left.span.cmp(&right.span))
            .then_with(|| left.message.cmp(&right.message))
    });
    diagnostics
}

fn validate_session(project: &Project, diagnostics: &mut Vec<Diagnostic>) {
    let session = &project.session.value;
    let cps = &session.cps;
    if !cps.value.is_finite() || cps.value <= 0.0 {
        diagnostics.push(Diagnostic::error(
            "session.cps",
            "session.cps must be a finite number greater than 0",
            cps.byte_span(),
        ));
    }

    if let Some(start) = &session.start {
        if start.value.trim().is_empty() {
            diagnostics.push(Diagnostic::error(
                "session.start",
                "session.start must not be empty",
                start.byte_span(),
            ));
        } else if !project.scenes.contains_key(&start.value) {
            diagnostics.push(Diagnostic::error(
                "scene.reference",
                format!(
                    "unknown scene `{}` referenced by session.start",
                    start.value
                ),
                start.byte_span(),
            ));
        }
    }
}

fn validate_mixer(project: &Project, diagnostics: &mut Vec<Diagnostic>) {
    let Some(mixer) = &project.mixer else {
        return;
    };
    let gain = &mixer.value.master_gain;
    if !gain.value.is_finite() || gain.value < 0.0 {
        diagnostics.push(Diagnostic::error(
            "mixer.master_gain",
            "mixer.master_gain must be a finite number greater than or equal to 0",
            gain.byte_span(),
        ));
    }
}

fn validate_tracks(project: &Project, diagnostics: &mut Vec<Diagnostic>) {
    for (track_name, track) in project.tracks.iter() {
        let name = &track_name.value;
        if name.trim().is_empty() {
            diagnostics.push(Diagnostic::error(
                "track.name",
                "track name must not be empty",
                track_name.byte_span(),
            ));
            continue;
        }

        let track = &track.value;
        if track.plugin.value.trim().is_empty() {
            diagnostics.push(Diagnostic::error(
                "track.plugin",
                format!("track `{name}` must specify a non-empty `plugin` bundle path"),
                track.plugin.byte_span(),
            ));
        }
        if track
            .plugin_id
            .as_ref()
            .is_some_and(|id| id.value.trim().is_empty())
        {
            diagnostics.push(Diagnostic::error(
                "track.plugin_id",
                format!("track `{name}` plugin_id must not be empty"),
                track.plugin_id.as_ref().and_then(SpannedExt::byte_span),
            ));
        }
        if track
            .patch
            .as_ref()
            .is_some_and(|patch| patch.value.trim().is_empty())
        {
            diagnostics.push(Diagnostic::error(
                "track.patch",
                format!("track `{name}` patch must not be empty"),
                track.patch.as_ref().and_then(SpannedExt::byte_span),
            ));
        }

        let gain = &track.gain;
        if !gain.value.is_finite() || gain.value < 0.0 {
            diagnostics.push(Diagnostic::error(
                "track.gain",
                format!("track `{name}` gain must be a finite number greater than or equal to 0"),
                gain.byte_span(),
            ));
        }

        let pan = &track.pan;
        if !pan.value.is_finite() || !(-1.0..=1.0).contains(&pan.value) {
            diagnostics.push(Diagnostic::error(
                "track.pan",
                format!("track `{name}` pan must be a finite number between -1 and 1"),
                pan.byte_span(),
            ));
        }

        for (alias_name, parameter) in track.aliases.iter() {
            if alias_name.value.trim().is_empty() {
                diagnostics.push(Diagnostic::error(
                    "track.aliases",
                    format!("track `{name}` has an empty parameter alias name"),
                    alias_name.byte_span(),
                ));
            }
            if let crate::project::model::ParamRef::Path(path) = &parameter.value
                && path.trim().is_empty()
            {
                diagnostics.push(Diagnostic::error(
                    "track.aliases",
                    format!(
                        "track `{name}` alias `{}` must not reference an empty parameter path",
                        alias_name.value
                    ),
                    parameter.byte_span(),
                ));
            }
        }

        for (param_name, value) in track.params.iter() {
            if param_name.value.trim().is_empty() {
                diagnostics.push(Diagnostic::error(
                    "track.params",
                    format!("track `{name}` has an empty parameter name"),
                    param_name.byte_span(),
                ));
            }
            if !value.value.is_finite() {
                diagnostics.push(Diagnostic::error(
                    "track.params",
                    format!(
                        "track `{name}` parameter `{}` must be a finite number",
                        param_name.value
                    ),
                    value.byte_span(),
                ));
            }
        }
    }
}

fn validate_clips(project: &Project, diagnostics: &mut Vec<Diagnostic>) {
    for (clip_name, clip) in project.clips.iter() {
        let name = &clip_name.value;
        if name.trim().is_empty() {
            diagnostics.push(Diagnostic::error(
                "clip.name",
                "clip name must not be empty",
                clip_name.byte_span(),
            ));
            continue;
        }

        let clip = &clip.value;
        if clip.track.value.trim().is_empty() {
            diagnostics.push(Diagnostic::error(
                "clip.track",
                format!("clip `{name}` must specify a non-empty `track`"),
                clip.track.byte_span(),
            ));
        } else if !project.tracks.contains_key(&clip.track.value) {
            diagnostics.push(Diagnostic::error(
                "track.reference",
                format!(
                    "clip `{name}` references unknown track `{}`",
                    clip.track.value
                ),
                clip.track.byte_span(),
            ));
        }

        validate_notes(&clip.notes, name, "notes", diagnostics);
        if let Some(random_notes) = &clip.random_notes {
            validate_notes(random_notes, name, "randomNotes", diagnostics);
        }

        if clip.pattern.value.trim().is_empty() {
            diagnostics.push(Diagnostic::error(
                "clip.pattern",
                format!("clip `{name}` pattern must not be empty"),
                clip.pattern.byte_span(),
            ));
        }
        if clip.cycles.value == 0 {
            diagnostics.push(Diagnostic::error(
                "clip.cycles",
                format!("clip `{name}` cycles must be greater than 0"),
                clip.cycles.byte_span(),
            ));
        }
        if let Some(sizzle_reps) = &clip.sizzle_reps
            && sizzle_reps.value == 0
        {
            diagnostics.push(Diagnostic::error(
                "clip.sizzleReps",
                format!("clip `{name}` sizzleReps must be greater than 0"),
                sizzle_reps.byte_span(),
            ));
        }
        if let Some(accent) = &clip.accent
            && accent.value.is_empty()
        {
            diagnostics.push(Diagnostic::error(
                "clip.accent",
                format!("clip `{name}` accent must not be empty"),
                accent.byte_span(),
            ));
        }
        if let Some(amp) = &clip.amp
            && (!amp.value.is_finite() || amp.value < 0.0)
        {
            diagnostics.push(Diagnostic::error(
                "clip.amp",
                format!("clip `{name}` amp must be a finite number greater than or equal to 0"),
                amp.byte_span(),
            ));
        }
        if let Some(accent_low) = &clip.accent_low
            && (!accent_low.value.is_finite() || accent_low.value < 0.0)
        {
            diagnostics.push(Diagnostic::error(
                "clip.accentLow",
                format!(
                    "clip `{name}` accentLow must be a finite number greater than or equal to 0"
                ),
                accent_low.byte_span(),
            ));
        }
    }
}

fn validate_notes(
    notes: &Spanned<Notes>,
    clip_name: &str,
    field_name: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match &notes.value {
        Notes::Text(text) => {
            if text.trim().is_empty() {
                diagnostics.push(Diagnostic::error(
                    "clip.notes",
                    format!("clip `{clip_name}` {field_name} must not be empty"),
                    notes.byte_span(),
                ));
            }
        }
        Notes::List(items) => {
            if items.is_empty() {
                diagnostics.push(Diagnostic::error(
                    "clip.notes",
                    format!("clip `{clip_name}` {field_name} must not be empty"),
                    notes.byte_span(),
                ));
                return;
            }
            for item in items {
                match &item.value {
                    crate::project::model::NoteItem::Note(note) => {
                        if note.trim().is_empty() {
                            diagnostics.push(Diagnostic::error(
                                "clip.notes",
                                format!("clip `{clip_name}` {field_name} contains an empty note"),
                                item.byte_span(),
                            ));
                        }
                    }
                    crate::project::model::NoteItem::Chord(chord) => {
                        if chord.is_empty() {
                            diagnostics.push(Diagnostic::error(
                                "clip.notes",
                                format!("clip `{clip_name}` {field_name} contains an empty chord"),
                                item.byte_span(),
                            ));
                        }
                        for note in chord {
                            if note.value.trim().is_empty() {
                                diagnostics.push(Diagnostic::error(
                                    "clip.notes",
                                    format!(
                                        "clip `{clip_name}` {field_name} chord contains an empty note"
                                    ),
                                    note.byte_span(),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn validate_scenes(project: &Project, diagnostics: &mut Vec<Diagnostic>) {
    for (scene_name, scene) in project.scenes.iter() {
        let name = &scene_name.value;
        if name.trim().is_empty() {
            diagnostics.push(Diagnostic::error(
                "scene.name",
                "scene name must not be empty",
                scene_name.byte_span(),
            ));
            continue;
        }

        let scene = &scene.value;
        if let Some(key) = &scene.key
            && key.value.chars().count() != 1
        {
            diagnostics.push(Diagnostic::error(
                "scene.key",
                format!("scene `{name}` key must be exactly one character"),
                key.byte_span(),
            ));
        }

        for (track_name, clip_names) in scene.clips.iter() {
            if track_name.value.trim().is_empty() {
                diagnostics.push(Diagnostic::error(
                    "scene.clips",
                    format!("scene `{name}` has an empty track name in clips"),
                    track_name.byte_span(),
                ));
            } else if !project.tracks.contains_key(&track_name.value) {
                diagnostics.push(Diagnostic::error(
                    "track.reference",
                    format!(
                        "scene `{name}` references unknown track `{}`",
                        track_name.value
                    ),
                    track_name.byte_span(),
                ));
            }

            for clip_name in &clip_names.value {
                if clip_name.value.trim().is_empty() {
                    diagnostics.push(Diagnostic::error(
                        "scene.clips",
                        format!("scene `{name}` contains an empty clip reference"),
                        clip_name.byte_span(),
                    ));
                    continue;
                }
                let Some(clip) = project.clips.get(&clip_name.value) else {
                    diagnostics.push(Diagnostic::error(
                        "clip.reference",
                        format!(
                            "scene `{name}` references unknown clip `{}`",
                            clip_name.value
                        ),
                        clip_name.byte_span(),
                    ));
                    continue;
                };
                if clip.value.track.value != track_name.value {
                    diagnostics.push(Diagnostic::error(
                        "scene.clip_track",
                        format!(
                            "scene `{name}` places clip `{}` under track `{}`, but the clip belongs to track `{}`",
                            clip_name.value, track_name.value, clip.value.track.value
                        ),
                        clip_name.byte_span(),
                    ));
                }
            }
        }

        if let Some(follow) = &scene.follow {
            if follow.value.after.value == 0 {
                diagnostics.push(Diagnostic::error(
                    "scene.follow.after",
                    format!("scene `{name}` follow.after must be greater than 0"),
                    follow.value.after.byte_span(),
                ));
            }
            let next = &follow.value.next;
            if next.value.trim().is_empty() {
                diagnostics.push(Diagnostic::error(
                    "scene.follow.next",
                    format!("scene `{name}` follow.next must not be empty"),
                    next.byte_span(),
                ));
            } else if next.value != "self" && !project.scenes.contains_key(&next.value) {
                diagnostics.push(Diagnostic::error(
                    "scene.reference",
                    format!(
                        "scene `{name}` follow.next references unknown scene `{}`",
                        next.value
                    ),
                    next.byte_span(),
                ));
            }
        }
    }
}
