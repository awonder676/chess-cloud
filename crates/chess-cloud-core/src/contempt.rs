use serde::{Deserialize, Serialize};
use std::fmt;

/// Lc0 `ContemptMode` UCI option values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContemptMode {
    Disable,
    Play,
    WhiteSideAnalysis,
    BlackSideAnalysis,
}

impl ContemptMode {
    pub fn as_uci_value(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Play => "play",
            Self::WhiteSideAnalysis => "white_side_analysis",
            Self::BlackSideAnalysis => "black_side_analysis",
        }
    }
}

impl fmt::Display for ContemptMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_uci_value())
    }
}

/// Built-in switchable Lc0 contempt presets for 1-click GUI / CLI switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContemptProfileId {
    Objective,
    WhitePrep,
    BlackPrep,
    MustWinWhite,
    MustWinBlack,
    ArmageddonWhite,
    Custom,
}

impl ContemptProfileId {
    pub fn all_presets() -> &'static [ContemptProfileId] {
        &[
            Self::Objective,
            Self::WhitePrep,
            Self::BlackPrep,
            Self::MustWinWhite,
            Self::MustWinBlack,
            Self::ArmageddonWhite,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Objective => "objective",
            Self::WhitePrep => "white-prep",
            Self::BlackPrep => "black-prep",
            Self::MustWinWhite => "must-win-white",
            Self::MustWinBlack => "must-win-black",
            Self::ArmageddonWhite => "armageddon-white",
            Self::Custom => "custom",
        }
    }
}

impl fmt::Display for ContemptProfileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Complete Lc0 WDL/Contempt configuration mapped directly to UCI `setoption` commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContemptProfile {
    pub id: ContemptProfileId,
    pub label: String,
    pub description: String,
    pub contempt_mode: ContemptMode,
    pub wdl_calibration_elo: i32,
    pub contempt: i32,
    pub wdl_eval_objectivity: f64,
    pub draw_score: f64,
}

impl ContemptProfile {
    pub fn preset(id: ContemptProfileId) -> Self {
        match id {
            ContemptProfileId::Objective => Self {
                id,
                label: "Objective".to_string(),
                description: "Pure objective evaluation with contempt disabled.".to_string(),
                contempt_mode: ContemptMode::Disable,
                wdl_calibration_elo: 0,
                contempt: 0,
                wdl_eval_objectivity: 1.0,
                draw_score: 0.0,
            },
            ContemptProfileId::WhitePrep => Self {
                id,
                label: "White Prep".to_string(),
                description: "White pushes for winning chances in opening prep while keeping objective evals."
                    .to_string(),
                contempt_mode: ContemptMode::WhiteSideAnalysis,
                wdl_calibration_elo: 2700,
                contempt: 100,
                wdl_eval_objectivity: 1.0,
                draw_score: 0.0,
            },
            ContemptProfileId::BlackPrep => Self {
                id,
                label: "Black Prep".to_string(),
                description: "Black seeks combative, winning lines in opening prep while keeping objective evals."
                    .to_string(),
                contempt_mode: ContemptMode::BlackSideAnalysis,
                wdl_calibration_elo: 2700,
                contempt: 100,
                wdl_eval_objectivity: 1.0,
                draw_score: 0.0,
            },
            ContemptProfileId::MustWinWhite => Self {
                id,
                label: "Must-Win (White)".to_string(),
                description: "Aggressive contempt and draw penalty to force winning attempts as White."
                    .to_string(),
                contempt_mode: ContemptMode::WhiteSideAnalysis,
                wdl_calibration_elo: 2600,
                contempt: 150,
                wdl_eval_objectivity: 0.5,
                draw_score: -0.5,
            },
            ContemptProfileId::MustWinBlack => Self {
                id,
                label: "Must-Win (Black)".to_string(),
                description: "Aggressive contempt and draw penalty to force winning attempts as Black."
                    .to_string(),
                contempt_mode: ContemptMode::BlackSideAnalysis,
                wdl_calibration_elo: 2600,
                contempt: 150,
                wdl_eval_objectivity: 0.5,
                draw_score: -0.5,
            },
            ContemptProfileId::ArmageddonWhite => Self {
                id,
                label: "Armageddon (White)".to_string(),
                description: "Draw counts as a loss for White (DrawScore = -1.0); maximum aggression."
                    .to_string(),
                contempt_mode: ContemptMode::WhiteSideAnalysis,
                wdl_calibration_elo: 2600,
                contempt: 200,
                wdl_eval_objectivity: 0.0,
                draw_score: -1.0,
            },
            ContemptProfileId::Custom => Self::preset(ContemptProfileId::Objective),
        }
    }

    pub fn all_presets() -> Vec<Self> {
        ContemptProfileId::all_presets()
            .iter()
            .copied()
            .map(Self::preset)
            .collect()
    }

    /// Generate the exact UCI `setoption` commands for Lc0 (including Matthew Sadler's BT4 calibration).
    pub fn to_uci_commands(&self) -> Vec<String> {
        let mut cmds = vec![
            format!("setoption name ContemptMode value {}", self.contempt_mode.as_uci_value()),
            format!("setoption name WDLCalibrationElo value {}", self.wdl_calibration_elo),
            format!("setoption name Contempt value {}", self.contempt),
            format!("setoption name WDLEvalObjectivity value {:.2}", self.wdl_eval_objectivity),
            format!("setoption name DrawScore value {:.2}", self.draw_score),
        ];
        if self.contempt_mode != ContemptMode::Disable {
            cmds.push("setoption name WDLDrawRateReference value 0.58".to_string());
            cmds.push("setoption name WDLContemptAttenuation value 0.5".to_string());
            cmds.push("setoption name ScoreType value WDL_mu".to_string());
        } else {
            cmds.push("setoption name ScoreType value centipawn".to_string());
        }
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uci_commands_include_all_five_options() {
        let profile = ContemptProfile::preset(ContemptProfileId::WhitePrep);
        let cmds = profile.to_uci_commands();
        assert!(cmds.len() >= 5);
        assert_eq!(cmds[0], "setoption name ContemptMode value white_side_analysis");
        assert_eq!(cmds[1], "setoption name WDLCalibrationElo value 2700");
        assert_eq!(cmds[2], "setoption name Contempt value 100");
        assert_eq!(cmds[3], "setoption name WDLEvalObjectivity value 1.00");
        assert_eq!(cmds[4], "setoption name DrawScore value 0.00");
    }
}
