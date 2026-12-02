//! WCAG 体检。安装确认卡、主题管理卡与 CI 回归共用同一套断言。
//!
//! 门槛沿用现有 UI 测试：正文 AA 4.5:1，10px 小字 AAA 7.0:1，焦点环等非文字 3.0:1。
//! 体检失败只提示、不阻断安装；结构错误才由 [`crate::manifest::ThemeManifest::validate`] 拦截。

use crate::color::Rgba8;
use crate::tokens::ThemeTokens;

/// 正文与控件文字的 AA 门槛。
pub const AA_TEXT: f32 = 4.5;
/// 10px 标签文字按 AAA。
pub const AAA_SMALL: f32 = 7.0;
/// 焦点环、图标等非文字对比度。
pub const NON_TEXT: f32 = 3.0;

/// 一项对比度检查。
#[derive(Clone, Debug, PartialEq)]
pub struct ContrastCheck {
    /// 稳定 ID，供测试与 CI 精确定位。
    pub id: String,
    /// 面向用户的说明。
    pub label: String,
    pub foreground: Rgba8,
    pub background: Rgba8,
    pub ratio: f32,
    pub required: f32,
    pub passed: bool,
}

/// 提示级别。体检问题不阻断安装，只显示在主题卡上。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
}

/// 非对比度的结构提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditIssue {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
}

/// 一次主题解析的完整体检结果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThemeAudit {
    pub checks: Vec<ContrastCheck>,
    pub issues: Vec<AuditIssue>,
}

impl ThemeAudit {
    /// 对最终令牌逐项计算。半透明色先压到底图上再算。
    #[must_use]
    pub fn evaluate(tokens: &ThemeTokens) -> Self {
        let mut checks = Vec::with_capacity(40);
        for (layer_id, layer_label, surface) in [
            ("panel", "主内容板", tokens.panel),
            ("paper", "窗口外壳", tokens.paper),
            ("chip", "凹槽与胶囊", tokens.chip),
            ("hover", "悬停行", tokens.hover),
            ("cursor", "光标行", tokens.cursor),
        ] {
            for (fg_id, fg_label, fg) in [
                ("text", "正文", tokens.ink),
                ("text_muted", "次级文字", tokens.ink2),
                ("text_faint", "三级文字", tokens.faint),
            ] {
                checks.push(check(
                    format!("{fg_id}_on_{layer_id}"),
                    format!("{fg_label}压在{layer_label}上"),
                    fg,
                    surface,
                    AA_TEXT,
                ));
            }
        }

        for (id, label, fg, bg, required) in [
            (
                "on_signal_on_signal",
                "强调色块上的字",
                tokens.on_signal,
                tokens.signal,
                AA_TEXT,
            ),
            (
                "on_signal_on_accent_hover",
                "强调色悬停块上的字",
                tokens.on_signal,
                tokens.accent_hover,
                AA_TEXT,
            ),
            (
                "on_signal_on_accent_press",
                "强调色按下块上的字",
                tokens.on_signal,
                tokens.accent_press,
                AA_TEXT,
            ),
            (
                "on_control_on_control",
                "主按钮上的字",
                tokens.on_control,
                tokens.control,
                AA_TEXT,
            ),
            (
                "on_control_hover_on_control_hover",
                "主按钮悬停时的字",
                tokens.on_control_hover,
                tokens.control_hover,
                AA_TEXT,
            ),
            (
                "on_danger_on_danger",
                "危险按钮上的字",
                tokens.on_danger,
                tokens.danger,
                AA_TEXT,
            ),
            (
                "danger_on_panel",
                "危险色文字压在板上",
                tokens.danger,
                tokens.panel,
                AA_TEXT,
            ),
            (
                "tag_fg_on_tag_bg",
                "10px 格式标签",
                tokens.tag_fg,
                tokens.tag_bg,
                AAA_SMALL,
            ),
            (
                "active_row_fg_on_active_row_bg",
                "正在播放行的高亮字",
                tokens.active_row_fg,
                tokens.active_row_bg,
                AA_TEXT,
            ),
            (
                "on_tactical_on_tactical",
                "战术高亮上的字",
                tokens.on_tactical,
                tokens.tactical,
                AA_TEXT,
            ),
            (
                "bond_fg_on_bond_bg",
                "羁绊胶囊上的字",
                tokens.bond_fg,
                tokens.bond_bg,
                AA_TEXT,
            ),
            (
                "dialogue_fg_on_dialogue_bg",
                "对话框正文",
                tokens.dialogue_fg,
                tokens.dialogue_bg,
                AA_TEXT,
            ),
            (
                "like_accent_on_panel",
                "收藏图标对板面",
                tokens.like_accent,
                tokens.panel,
                NON_TEXT,
            ),
            (
                "trace_on_panel",
                "焦点环压在板上",
                tokens.trace,
                tokens.panel,
                NON_TEXT,
            ),
            (
                "trace_on_paper",
                "焦点环压在外壳上",
                tokens.trace,
                tokens.paper,
                NON_TEXT,
            ),
            (
                "trace_on_chip",
                "焦点环压在胶囊上",
                tokens.trace,
                tokens.chip,
                NON_TEXT,
            ),
        ] {
            checks.push(check(id, label, fg, bg, required));
        }

        let mut issues = Vec::new();
        for (name, color) in [("paper", tokens.paper), ("panel", tokens.panel)] {
            if color.is_pure_black() {
                issues.push(AuditIssue {
                    severity: Severity::Warning,
                    code: "pure_black",
                    message: format!("{name} 使用了纯黑 #000000，建议保留一档灰以托住柔和阴影"),
                });
            }
        }
        if tokens.panel.relative_luminance() + 0.001 < tokens.paper.relative_luminance() {
            issues.push(AuditIssue {
                severity: Severity::Info,
                code: "panel_darker_than_paper",
                message: "主内容板比窗口外壳暗；若这是刻意的深色分区可以忽略".to_owned(),
            });
        }
        if tokens
            .scrim
            .composite_over(tokens.panel)
            .relative_luminance()
            >= tokens.panel.relative_luminance()
        {
            issues.push(AuditIssue {
                severity: Severity::Warning,
                code: "scrim_not_darkening",
                message: "遮罩没有压暗内容，弹窗会与背景糊在一起".to_owned(),
            });
        }

        Self { checks, issues }
    }

    #[must_use]
    pub fn failure_count(&self) -> usize {
        self.checks.iter().filter(|check| !check.passed).count()
    }

    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.failure_count() == 0 && self.issues.is_empty()
    }

    pub fn failing(&self) -> impl Iterator<Item = &ContrastCheck> {
        self.checks.iter().filter(|check| !check.passed)
    }

    /// 主题卡上的一行摘要。
    #[must_use]
    pub fn summary(&self) -> String {
        let failures = self.failure_count();
        if failures == 0 {
            format!(
                "WCAG 通过：{} 项检查{}",
                self.checks.len(),
                if self.issues.is_empty() {
                    String::new()
                } else {
                    format!("，{} 条提示", self.issues.len())
                }
            )
        } else {
            format!(
                "WCAG 有 {failures} 项未达标（共 {} 项检查，{} 条提示）",
                self.checks.len(),
                self.issues.len()
            )
        }
    }
}

fn check(
    id: impl Into<String>,
    label: impl Into<String>,
    foreground: Rgba8,
    background: Rgba8,
    required: f32,
) -> ContrastCheck {
    let ratio = foreground.contrast_on(background);
    ContrastCheck {
        id: id.into(),
        label: label.into(),
        foreground,
        background,
        ratio,
        required,
        passed: ratio >= required,
    }
}

#[cfg(test)]
mod tests {
    use super::{AA_TEXT, NON_TEXT, ThemeAudit};
    use crate::color::Rgba8;
    use crate::tokens::{Appearance, ThemeTokens};

    #[test]
    fn builtin_theme_passes_every_check_in_both_modes() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let audit = ThemeAudit::evaluate(&ThemeTokens::builtin(appearance));
            let failing: Vec<_> = audit
                .failing()
                .map(|check| format!("{}={:.2}", check.id, check.ratio))
                .collect();
            assert!(
                audit.failure_count() == 0,
                "{appearance:?} 内置主题体检未通过：{failing:?}"
            );
            assert!(
                audit.is_clean(),
                "{appearance:?} 不应有结构提示：{:?}",
                audit.issues
            );
        }
    }

    #[test]
    fn low_contrast_is_reported_precisely() {
        let mut tokens = ThemeTokens::builtin(Appearance::Light);
        tokens.ink = Rgba8::WHITE;
        let audit = ThemeAudit::evaluate(&tokens);
        let check = audit
            .checks
            .iter()
            .find(|check| check.id == "text_on_panel")
            .expect("必须有正文对板的检查");
        assert!(!check.passed);
        assert_eq!(check.required, AA_TEXT);
        assert!(check.ratio < 1.1);
    }

    #[test]
    fn pure_black_surfaces_are_flagged() {
        let mut tokens = ThemeTokens::builtin(Appearance::Dark);
        tokens.paper = Rgba8::BLACK;
        tokens.panel = Rgba8::BLACK;
        let audit = ThemeAudit::evaluate(&tokens);
        assert!(
            audit
                .issues
                .iter()
                .filter(|issue| issue.code == "pure_black")
                .count()
                >= 2,
            "纸色与板色都要单独提示"
        );
    }

    #[test]
    fn focus_ring_uses_the_non_text_threshold() {
        let tokens = ThemeTokens::builtin(Appearance::Light);
        let audit = ThemeAudit::evaluate(&tokens);
        let ring = audit
            .checks
            .iter()
            .find(|check| check.id == "trace_on_panel")
            .expect("焦点环检查");
        assert_eq!(ring.required, NON_TEXT);
    }
}
