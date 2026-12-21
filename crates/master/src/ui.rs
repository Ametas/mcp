//! Admin-editable UI settings stored in `ui_settings`.
use crate::db::Db;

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
    use super::validate_currency;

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
}
