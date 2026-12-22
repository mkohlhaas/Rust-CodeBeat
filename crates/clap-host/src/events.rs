/// A host event stamped with an absolute frame position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScheduledEvent {
    /// Absolute host frame (frames since stream start).
    pub frame: u64,
    pub kind: EventKind,
}

impl ScheduledEvent {
    pub fn note_on(frame: u64, key: u8, velocity: f32) -> Self {
        Self {
            frame,
            kind: EventKind::NoteOn { key, velocity },
        }
    }

    pub fn note_off(frame: u64, key: u8, velocity: f32) -> Self {
        Self {
            frame,
            kind: EventKind::NoteOff { key, velocity },
        }
    }

    pub fn param_value(frame: u64, id: u32, value: f64) -> Self {
        Self {
            frame,
            kind: EventKind::ParamValue { id, value },
        }
    }
}

/// Events understood by the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EventKind {
    NoteOn { key: u8, velocity: f32 },
    NoteOff { key: u8, velocity: f32 },
    ParamValue { id: u32, value: f64 },
}
