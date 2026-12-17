//! Embedded official Agent Harness Skill (`skill/firefly/SKILL.md`) installer.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::Serialize;

/// Official Firefly Agent Harness skill embedded into the `firefly` binary at compile time.
pub const OFFICIAL_SKILL_MD: &str = include_str!("../../../skill/firefly/SKILL.md");

/// Built-in target directory presets for `firefly skill install`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SkillTarget {
    /// Installs to `~/.claude/skills/firefly/SKILL.md`.
    Claude,
    /// Installs to `~/.agents/skills/firefly/SKILL.md`.
    Agents,
}

impl SkillTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agents => "agents",
        }
    }
}

/// Structured result returned by `firefly skill install`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInstallResult {
    pub target: String,
    pub path: String,
    pub bytes: usize,
}

fn resolve_install_path(target: Option<SkillTarget>, dest: Option<PathBuf>) -> (String, PathBuf) {
    if let Some(dir) = dest {
        return (
            "custom".to_string(),
            dir.join("firefly").join("SKILL.md"),
        );
    }

    let chosen = target.unwrap_or(SkillTarget::Claude);
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let root = match chosen {
        SkillTarget::Claude => home.join(".claude").join("skills"),
        SkillTarget::Agents => home.join(".agents").join("skills"),
    };
    (
        chosen.as_str().to_string(),
        root.join("firefly").join("SKILL.md"),
    )
}

fn atomic_write_skill(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create skill directory {}", parent.display()))?;
    }

    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    let write_res: Result<()> = (|| {
        let mut file = fs::File::create(&tmp_path)
            .with_context(|| format!("failed to create temp skill file {}", tmp_path.display()))?;
        file.write_all(content)
            .with_context(|| format!("failed to write temp skill file {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync temp skill file {}", tmp_path.display()))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "failed to atomically replace {} with {}",
                path.display(),
                tmp_path.display()
            )
        });
    }

    Ok(())
}

/// Atomically installs the embedded Firefly `SKILL.md` into the requested target directory.
pub fn install_skill(
    target: Option<SkillTarget>,
    dest: Option<PathBuf>,
) -> Result<SkillInstallResult> {
    let (target_label, dest_path) = resolve_install_path(target, dest);
    let bytes = OFFICIAL_SKILL_MD.as_bytes();
    atomic_write_skill(&dest_path, bytes)?;

    let display_path = fs::canonicalize(&dest_path)
        .unwrap_or(dest_path)
        .display()
        .to_string();

    Ok(SkillInstallResult {
        target: target_label,
        path: display_path,
        bytes: bytes.len(),
    })
}
