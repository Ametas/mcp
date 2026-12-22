//! Admin-editable UI settings stored in `ui_settings`.
use crate::db::Db;

pub const DEFAULT_NOTICE_TTL_MIN: i64 = 60;
pub const DEFAULT_REMINDER_MIN: i64 = 30;

pub fn validate_notice_ttl(min: i64) -> anyhow::Result<i64> {
    anyhow::ensure!(
        (0..=2820).contains(&min),
        "время удаления — от 0 до 2820 минут"
    );
    Ok(min)
}

pub fn validate_reminder_min(min: i64) -> anyhow::Result<i64> {
    anyhow::ensure!(
        (0..=1440).contains(&min),
        "время напоминания — от 0 до 1440 минут"
    );
    Ok(min)
}

pub async fn notice_ttl_min(db: &Db) -> sqlx::Result<i64> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = 'tg_notice_ttl_min'")
            .fetch_optional(db)
            .await?;
    Ok(value
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|v| validate_notice_ttl(v).ok())
        .unwrap_or(DEFAULT_NOTICE_TTL_MIN))
}

pub async fn save_notice_ttl(db: &Db, min: i64) -> anyhow::Result<()> {
    let value = validate_notice_ttl(min)?;
    sqlx::query(
        "INSERT INTO ui_settings (key, value) VALUES ('tg_notice_ttl_min', $1) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(value.to_string())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn reminder_min(db: &Db) -> sqlx::Result<i64> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = 'tg_reminder_min'")
            .fetch_optional(db)
            .await?;
    Ok(value
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|v| validate_reminder_min(v).ok())
        .unwrap_or(DEFAULT_REMINDER_MIN))
}

pub async fn save_reminder_min(db: &Db, min: i64) -> anyhow::Result<()> {
    let value = validate_reminder_min(min)?;
    sqlx::query(
        "INSERT INTO ui_settings (key, value) VALUES ('tg_reminder_min', $1) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(value.to_string())
    .execute(db)
    .await?;
    Ok(())
}

pub fn validate_currency(raw: &str) -> anyhow::Result<String> {
    let value = raw.trim();
    anyhow::ensure!(!value.is_empty(), "валюта не может быть пустой");
    anyhow::ensure!(
        value.chars().count() <= 16,
        "валюта не может быть длиннее 16 символов"
    );
    Ok(value.to_string())
}

pub async fn currency(db: &Db, default: &str) -> sqlx::Result<String> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM ui_settings WHERE key = 'currency'")
            .fetch_optional(db)
            .await?;
    Ok(value.unwrap_or_else(|| default.to_string()))
}

pub async fn save_currency(db: &Db, raw: &str) -> anyhow::Result<()> {
    let value = validate_currency(raw)?;
    sqlx::query(
        "INSERT INTO ui_settings (key, value) VALUES ('currency', $1) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(value)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{validate_currency, validate_notice_ttl, validate_reminder_min};

    #[test]
    fn currency_is_trimmed_and_bounded() {
        assert_eq!(validate_currency("  руб.  ").unwrap(), "руб.");
        assert!(validate_currency("").is_err());
        assert!(validate_currency("   ").is_err());
        assert!(validate_currency("1234567890123456").is_ok());
        assert!(validate_currency("12345678901234567").is_err());
        assert!(validate_currency("€€€€€€€€€€€€€€€€").is_ok());
        assert!(validate_currency("€€€€€€€€€€€€€€€€€").is_err());
    }

    #[test]
    fn notice_ttl_is_bounded() {
        for ok in [0, 60, 2820] {
            assert_eq!(validate_notice_ttl(ok).unwrap(), ok);
        }
        assert!(validate_notice_ttl(-1).is_err());
        assert!(validate_notice_ttl(2821).is_err());
    }

    #[test]
    fn reminder_min_is_bounded() {
        for ok in [0, 30, 1440] {
            assert_eq!(validate_reminder_min(ok).unwrap(), ok);
        }
        assert!(validate_reminder_min(-1).is_err());
        assert!(validate_reminder_min(1441).is_err());
    }
}
