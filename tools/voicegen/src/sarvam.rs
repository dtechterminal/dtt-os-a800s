//! Sarvam text-to-speech (`POST /text-to-speech`), as used for telephone voices.
//! The key comes from `SARVAM_API_KEY` and never appears in output or errors.

use crate::catalog::Voice;
use base64::Engine as _;
use std::time::Duration;

const URL: &str = "https://api.sarvam.ai/text-to-speech";

pub enum Failure {
    /// Retry after this many seconds (429).
    RateLimited(u64),
    /// Anything else. Not retried: the request may have been billed.
    Fatal(String),
}

pub struct Client {
    agent: ureq::Agent,
    key: String,
}

impl Client {
    pub fn from_env() -> Result<Client, String> {
        let key = std::env::var("SARVAM_API_KEY").unwrap_or_default();
        if key.trim().is_empty() {
            return Err("SARVAM_API_KEY is not set".into());
        }
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .build()
            .new_agent();
        Ok(Client {
            agent,
            key: key.trim().to_string(),
        })
    }

    /// One clip as WAV bytes at `rate`.
    pub fn speak(
        &self,
        model: &str,
        voice: &Voice,
        rate: u32,
        text: &str,
    ) -> Result<Vec<u8>, Failure> {
        let body = serde_json::json!({
            "text": text,
            "language_code": voice.language_code,
            "model": model,
            "speaker": voice.speaker,
            "pace": voice.pace,
            "speech_sample_rate": rate,
            "output_audio_codec": "wav",
        });
        let mut resp = self
            .agent
            .post(URL)
            .header("api-subscription-key", &self.key)
            .header("content-type", "application/json")
            .header("user-agent", "dtt-voicegen/0.1")
            .send(serde_json::to_vec(&body).unwrap())
            .map_err(|e| Failure::Fatal(format!("Sarvam unreachable: {e}")))?;
        let status = resp.status().as_u16();
        let retry = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let text_body = resp
            .body_mut()
            .with_config()
            .limit(32 << 20)
            .read_to_string()
            .map_err(|e| Failure::Fatal(format!("Sarvam response unreadable: {e}")))?;
        if status == 429 {
            return Err(Failure::RateLimited(retry.unwrap_or(20).clamp(1, 120)));
        }
        if status != 200 {
            // Sarvam's error body names the problem (credits, unknown speaker); it never echoes the key.
            let msg: String = text_body.chars().take(300).collect();
            return Err(Failure::Fatal(format!("Sarvam HTTP {status}: {msg}")));
        }
        let v: serde_json::Value = serde_json::from_str(&text_body)
            .map_err(|_| Failure::Fatal("Sarvam returned non-JSON".into()))?;
        let b64 = v["audios"][0]
            .as_str()
            .ok_or(Failure::Fatal("Sarvam response has no audio".into()))?;
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|_| Failure::Fatal("Sarvam audio is not base64".into()))
    }
}
