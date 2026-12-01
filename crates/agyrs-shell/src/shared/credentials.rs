//! Shared credential environment variable classification (used by env scrubbing and audit).

use regex::Regex;
use std::sync::LazyLock;

const SAFE_CLOUD_CONFIG: &[&str] = &[
    "AWS_PAGER",
    "MAX_TOKEN_LENGTH",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CA_BUNDLE",
    "GOOGLE_CHROME_BIN",
    "AZURE_CONFIG_DIR",
    "HF_DATASETS_CACHE",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "AWS_PROFILE",
    "AWS_STS_REGIONAL_ENDPOINTS",
    "OPENAI_BASE_URL",
    "ANTHROPIC_BASE_URL",
    "GEMINI_BASE_URL",
    "AWS_ENDPOINT_URL",
    "OPENAI_MODEL",
    "ANTHROPIC_MODEL",
    "MAX_TOKENS",
    "TOKEN_COUNT",
    "GOOGLE_CLOUD_PROJECT",
    "GCP_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AZURE_DEFAULTS_GROUP",
    "AZURE_DEFAULTS_LOCATION",
    "HF_HOME",
    "HF_HUB_CACHE",
    "HF_ENDPOINT",
    "HF_HUB_OFFLINE",
];

const EXPLICIT_SECRET_NAMES: &[&str] = &[
    "PGPASSWORD",
    "MYSQL_PWD",
    "SSHPASS",
    "REDISCLI_AUTH",
    "AUTHORIZATION",
    "PROXY_AUTHORIZATION",
    "DOCKER_AUTH_CONFIG",
    "SESSION_COOKIE",
];

static SECRET_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|_)(API_?KEYS?|TOKENS?|SECRETS?|PASSWORDS?|PASSWD|CREDENTIALS?|PRIVATE_?KEYS?|CLIENT_?SECRETS?|DATABASE_URL|REDIS_URL)($|_)")
        .expect("valid static secret name regex")
});

static SECRET_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|_)PASS$|PASSPHRASE|(?:PASSWORD|PASSWD|APIKEY|AUTHTOKEN|ACCESSTOKEN|REFRESHTOKEN|CLIENTSECRET|PRIVATEKEY)$")
        .expect("valid static secret suffix regex")
});

static SECRET_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(AWS|OPENAI|ANTHROPIC|GEMINI|GOOGLE|GCP|AZURE|DEEPSEEK|COHERE|MISTRAL|GROQ|PERPLEXITY|REPLICATE|HF)_")
        .expect("valid static secret prefix regex")
});

fn to_screaming_snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut prev: Option<char> = None;
    for ch in name.chars() {
        if ch == '-' {
            out.push('_');
            prev = Some('_');
            continue;
        }
        if let Some(p) = prev
            && (p.is_ascii_lowercase() || p.is_ascii_digit())
            && ch.is_ascii_uppercase()
        {
            out.push('_');
        }
        out.push(ch.to_ascii_uppercase());
        prev = Some(ch);
    }
    out
}

pub fn is_credential_name(name: &str) -> bool {
    // Only these exact underscore names are public; hyphenated or camel-case variants stay filtered.
    if name.eq_ignore_ascii_case("TOKEN_EXPIRES_IN")
        || name.eq_ignore_ascii_case("TOKEN_TYPE")
        || name.eq_ignore_ascii_case("AWS_DEFAULT_OUTPUT")
    {
        return false;
    }
    let upper = to_screaming_snake(name);
    if SAFE_CLOUD_CONFIG.contains(&upper.as_str()) {
        return false;
    }
    EXPLICIT_SECRET_NAMES.contains(&upper.as_str())
        || SECRET_NAME_RE.is_match(&upper)
        || SECRET_SUFFIX_RE.is_match(&upper)
        || SECRET_PREFIX_RE.is_match(&upper)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_public_config_names_only_on_exact_underscore_spelling() {
        assert!(!is_credential_name("TOKEN_EXPIRES_IN"));
        assert!(!is_credential_name("token_type"));
        assert!(!is_credential_name("AWS_DEFAULT_OUTPUT"));
        assert!(is_credential_name("TOKEN-EXPIRES-IN"));
        assert!(is_credential_name("tokenType"));
        assert!(is_credential_name("awsDefaultOutput"));
    }

    #[test]
    fn filters_known_secret_patterns_and_allows_safe_cloud_config() {
        assert!(is_credential_name("OPENAI_API_KEY"));
        assert!(is_credential_name("DOCKER_AUTH_CONFIG"));
        assert!(is_credential_name("SESSION_COOKIE"));
        assert!(is_credential_name("PROXY_AUTHORIZATION"));
        assert!(is_credential_name("myAuthToken"));
        assert!(!is_credential_name("COOKIE_DOMAIN"));
        assert!(!is_credential_name("AWS_REGION"));
        assert!(!is_credential_name("OPENAI_MODEL"));
    }
}
