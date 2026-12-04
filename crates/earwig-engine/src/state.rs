//! Session state machine: `Idle → Arming → Recording ⇄ Paused → Finalizing → Idle`,
//! plus `Error`. All transitions are validated here; the UI only renders.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum EngineState {
    Idle,
    Arming,
    Recording,
    Paused,
    Finalizing,
    #[serde(rename_all = "camelCase")]
    Error { message: String, recoverable: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Start,
    Armed,
    Pause,
    Resume,
    Stop,
    Finalized,
    Fail { message: String, recoverable: bool },
    Dismiss,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot {intent:?} while {from:?}")]
pub struct InvalidTransition {
    pub from: EngineState,
    pub intent: Intent,
}

impl EngineState {
    pub fn apply(&self, intent: Intent) -> Result<EngineState, InvalidTransition> {
        use EngineState as S;
        use Intent as I;
        let next = match (self, &intent) {
            (S::Idle | S::Error { .. }, I::Start) => S::Arming,
            (S::Arming, I::Armed) => S::Recording,
            (S::Recording, I::Pause) => S::Paused,
            (S::Paused, I::Resume) => S::Recording,
            (S::Recording | S::Paused, I::Stop) => S::Finalizing,
            (S::Finalizing, I::Finalized) => S::Idle,
            (_, I::Fail { message, recoverable }) => S::Error { message: message.clone(), recoverable: *recoverable },
            (S::Error { .. }, I::Dismiss) => S::Idle,
            _ => return Err(InvalidTransition { from: self.clone(), intent }),
        };
        Ok(next)
    }

    pub fn is_active(&self) -> bool {
        matches!(self, EngineState::Arming | EngineState::Recording | EngineState::Paused | EngineState::Finalizing)
    }
}

/// How mic and system audio are laid out in the output file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    /// Mic centred, system stereo, summed.
    #[default]
    Mixed,
    /// Mic on the left channel, system (mono) on the right.
    Split,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path() {
        let s = EngineState::Idle;
        let s = s.apply(Intent::Start).unwrap();
        let s = s.apply(Intent::Armed).unwrap();
        let s = s.apply(Intent::Pause).unwrap();
        let s = s.apply(Intent::Resume).unwrap();
        let s = s.apply(Intent::Stop).unwrap();
        assert_eq!(s, EngineState::Finalizing);
        assert_eq!(s.apply(Intent::Finalized).unwrap(), EngineState::Idle);
    }

    #[test]
    fn rejects_invalid() {
        assert!(EngineState::Idle.apply(Intent::Stop).is_err());
        assert!(EngineState::Recording.apply(Intent::Start).is_err());
        assert!(EngineState::Finalizing.apply(Intent::Pause).is_err());
    }

    #[test]
    fn error_can_restart_or_dismiss() {
        let e = EngineState::Recording.apply(Intent::Fail { message: "x".into(), recoverable: true }).unwrap();
        assert_eq!(e.apply(Intent::Start).unwrap(), EngineState::Arming);
        assert_eq!(e.apply(Intent::Dismiss).unwrap(), EngineState::Idle);
    }
}
