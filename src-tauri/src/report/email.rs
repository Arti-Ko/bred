//! Копия отчётов на почту — через Resend.
//!
//! Почему не SMTP Gmail: пароль приложения, зашитый в бинарь, открыл бы весь
//! ящик с журналами всех людей тому, кто разберёт приложение. Ключ Resend
//! умеет только отправлять, прочитать им ничего нельзя; утёкший отзывается в
//! кабинете одной кнопкой. Получатель — ящик, на который заведён Resend:
//! без своего домена Resend пишет только туда, и больше нам не нужно.
//!
//! Почта дублирует Telegram, а не заменяет: у части собеседников
//! api.telegram.org режет провайдер, и тогда отчёт доходит хотя бы письмом.

use anyhow::{anyhow, Context as _, Result};
use serde_json::json;
use std::time::Duration;

/// Отправитель без своего домена — общий адрес Resend.
const FROM: &str = "БРЕД <onboarding@resend.dev>";
/// Потолок Resend на письмо целиком — 40 МБ; с запасом на base64.
pub const MAX_ATTACHMENTS: usize = 28 * 1024 * 1024;

/// Вложение письма.
pub struct Attachment {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub struct Mailer {
    client: reqwest::Client,
    api: String,
    key: String,
    to: String,
}

impl Mailer {
    pub fn new(api: &str, key: &str, to: &str) -> Result<Self> {
        Ok(Self {
            client: crate::http::client(Duration::from_secs(120))?,
            api: api.trim_end_matches('/').to_string(),
            key: key.to_string(),
            to: to.to_string(),
        })
    }

    /// Отправить письмо. Вложения сверх потолка не берём, а говорим о них в тексте.
    pub async fn send(&self, subject: &str, html: &str, attachments: &[Attachment]) -> Result<()> {
        let (fit, skipped) = fit_attachments(attachments);
        let mut html = html.to_string();
        if !skipped.is_empty() {
            html.push_str(&format!(
                "<p>Не влезли в письмо (смотри в Telegram): {}</p>",
                crate::report::format::escape(&skipped.join(", "))
            ));
        }
        let body = json!({
            "from": FROM,
            "to": [self.to],
            "subject": subject,
            "html": html.replace('\n', "<br>\n"),
            "attachments": fit
                .iter()
                .map(|a| json!({
                    "filename": a.name,
                    "content": data_encoding::BASE64.encode(&a.bytes),
                }))
                .collect::<Vec<_>>(),
        });
        let resp = self
            .client
            .post(format!("{}/emails", self.api))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .context("почта не отвечает")?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(anyhow!(
            "почта отказала ({status}): {}",
            text.chars().take(200).collect::<String>()
        ))
    }
}

/// Какие вложения влезают в письмо — по порядку, пока хватает места.
fn fit_attachments(all: &[Attachment]) -> (Vec<&Attachment>, Vec<String>) {
    let mut used = 0;
    let mut fit = Vec::new();
    let mut skipped = Vec::new();
    for a in all {
        if used + a.bytes.len() <= MAX_ATTACHMENTS {
            used += a.bytes.len();
            fit.push(a);
        } else {
            skipped.push(a.name.clone());
        }
    }
    (fit, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_over_the_cap_are_named_not_sent() {
        let small = Attachment {
            name: "журнал.txt".into(),
            bytes: vec![0; 1024],
        };
        let huge = Attachment {
            name: "видео.mov".into(),
            bytes: vec![0; MAX_ATTACHMENTS],
        };
        let after = Attachment {
            name: "снимок.png".into(),
            bytes: vec![0; 10],
        };
        let all = [small, huge, after];
        let (fit, skipped) = fit_attachments(&all);
        let names: Vec<_> = fit.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["журнал.txt", "снимок.png"]);
        assert_eq!(skipped, ["видео.mov"]);
    }
}
