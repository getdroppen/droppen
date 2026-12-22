//! Rotation notifications, limit-reason and reset-time text, and continuation prompts.

use chrono::{DateTime, Datelike, TimeZone};

use super::Near;
use crate::limits::SCOPE_ALL;
use crate::rotation::ROTATION_CAP;
use droppen_sessions::account::{LimitClass, RotationOutcome};

/// What a limit of this class and scope means, in the words the prompt and the
/// notification use.
pub fn reason(class: LimitClass, scope: &str) -> String {
    match class {
        LimitClass::Session => "5 小时额度用完".to_string(),
        LimitClass::Weekly if scope == SCOPE_ALL => "每周额度用完".to_string(),
        LimitClass::Weekly => format!("{} 每周额度用完", family_title(scope)),
        LimitClass::Credit => "余额不足".to_string(),
        LimitClass::Auth => "登录凭据失效".to_string(),
        LimitClass::Rate => "请求过于频繁".to_string(),
        LimitClass::Other => "触发了用量限制".to_string(),
    }
}

/// `fable` → `Fable`.
fn family_title(family: &str) -> String {
    let mut chars = family.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// When a limit lifts, as the person reading about it on their phone would say
/// it in `now`'s zone: `23:10` today, `明天 07:00`, `9月30日 07:00` further out.
pub fn until_text<Tz: TimeZone>(until_ms: Option<i64>, now: &DateTime<Tz>) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let at = now.timezone().timestamp_millis_opt(until_ms?).single()?;
    let clock = at.format("%H:%M").to_string();
    let today = now.date_naive();
    let day = at.date_naive();
    Some(if day == today {
        clock
    } else if today.succ_opt() == Some(day) {
        format!("明天 {clock}")
    } else {
        format!("{}月{}日 {clock}", day.month(), day.day())
    })
}

/// [`until_text`] in this server's own zone.
pub fn until_text_local(until_ms: Option<i64>) -> Option<String> {
    until_text(until_ms, &chrono::Local::now())
}

/// `a` followed by `b`, with the space Chinese typesetting puts between a CJK
/// character and the Latin letter or digit after it: `的 5 小时`, `的 Fable`.
fn spaced(a: &str, b: &str) -> String {
    let latin = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    if !a.ends_with(' ') && !latin(a.chars().last()) && latin(b.chars().next()) {
        format!("{a} {b}")
    } else {
        format!("{a}{b}")
    }
}

/// A background task a switch cut short, as the continuation lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interrupted {
    /// What the task was asked to do, or its id when claude gave no description.
    pub description: String,
    /// Where its output went, when there is a file to read.
    pub output: Option<String>,
}

/// The message the new account's process is handed instead of the one that
/// failed.
///
/// Not the original prompt: that is already in the transcript, possibly with
/// half of its answer after it, and sending it again would run the half that
/// happened twice. This tells the model what changed and asks it to carry on.
pub fn continuation_prompt(from: &str, to: &str, reason: &str, until: Option<&str>, interrupted: &[Interrupted]) -> String {
    let mut text = format!(
        "[Droppen] 这个会话已从账号 {from} 自动切换到 {to}：{}",
        spaced(&format!("{from} 的"), reason)
    );
    if let Some(until) = until {
        text.push_str(&format!("，{until} 恢复"));
    }
    text.push_str("。上一条消息因此没有完成，请从中断处继续。");
    if !interrupted.is_empty() {
        text.push_str("\n\n以下后台子任务被中断，请检查它们的输出后按需重新派发：");
        for task in interrupted {
            text.push_str("\n- ");
            text.push_str(&task.description);
            if let Some(output) = &task.output {
                text.push_str(&format!("（输出：{output}）"));
            }
        }
    }
    text
}

/// What a near window is called in the notification: `5 小时额度`,
/// `每周额度`, `Fable 每周额度`.
fn window_words(class: LimitClass, scope: &str) -> String {
    match class {
        LimitClass::Session => "5 小时额度".to_string(),
        _ if scope == SCOPE_ALL => "每周额度".to_string(),
        _ => format!("{} 每周额度", family_title(scope)),
    }
}

/// A used percent as the notification says it: whole, and never past 100.
pub fn percent_text(used: f64) -> String {
    format!("{:.0}", used.clamp(0.0, 100.0))
}

/// The one line a phone is sent about a move ahead of a limit:
/// `已提前从 A 切换到 B（A 的 5 小时额度已用 96%，23:10 重置）`.
pub fn ahead_notice(from: &str, to: &str, near: &Near, until: Option<&str>) -> String {
    let used = format!(
        "{}已用 {}%",
        spaced(&format!("{from} 的"), &window_words(near.class, &near.scope)),
        percent_text(near.used_percent)
    );
    match until {
        Some(until) => format!("已提前从 {from} 切换到 {to}（{used}，{until} 重置）"),
        None => format!("已提前从 {from} 切换到 {to}（{used}）"),
    }
}

/// The line a session is shown when a window of its account is about to run
/// out and no account in the pool is known to have room to move it to:
/// `A 的 5 小时额度已用 96%，没有余量足够的账号可以提前切换，继续使用 A（23:10 重置）`.
pub fn ahead_stuck_notice(from: &str, near: &Near, until: Option<&str>) -> String {
    let used = format!(
        "{}已用 {}%",
        spaced(&format!("{from} 的"), &window_words(near.class, &near.scope)),
        percent_text(near.used_percent)
    );
    let stays = format!("{used}，没有余量足够的账号可以提前切换，继续使用 {from}");
    match until {
        Some(until) => format!("{stays}（{until} 重置）"),
        None => stays,
    }
}

/// The message a held session is handed when its own account's limit lifts
/// and nothing else took it over: the same account, carrying on.
pub fn resumed_prompt(account: &str) -> String {
    format!("[Droppen] 账号 {account} 的额度已恢复。上一条消息因额度用完没有完成，请从中断处继续。")
}

/// The one line a phone is sent about a decision.
pub fn notice(outcome: RotationOutcome, from: &str, to: &str, reason: &str, until: Option<&str>) -> String {
    let lifts = |text: &str| match until {
        Some(until) => format!("{text}（{until} 恢复）"),
        None => text.to_string(),
    };
    match outcome {
        RotationOutcome::Switched => match until {
            Some(until) => format!("已从 {from} 切到 {to}（{reason}，{until} 恢复）"),
            None => format!("已从 {from} 切到 {to}（{reason}）"),
        },
        RotationOutcome::NoCandidate => lifts(&format!("{}，没有可切换的账号", spaced(&format!("{from} 的"), reason))),
        RotationOutcome::CapReached => lifts(&format!(
            "{}，已连续自动切换 {ROTATION_CAP} 次，不再切换",
            spaced(&format!("{from} 的"), reason)
        )),
    }
}
