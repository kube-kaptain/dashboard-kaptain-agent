//! Sends a report to the api.

use crate::config::Config;
use crate::report::Report;
use anyhow::{Context, Result, bail};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use std::time::Duration;

/// How long one push may take, start to finish.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The header the edge key travels in. Its own, and not Authorization,
/// which carries the token.
pub const EDGE_KEY_HEADER: &str = "x-dashboard-kaptain-edge-key";

pub struct Pusher {
    client: reqwest::Client,
    url: String,
    token: String,
    edge_key: Option<String>,
}

impl Pusher {
    /// The image the agent runs in holds nothing but the agent: no
    /// certificate store to trust the api by. So the roots are compiled in,
    /// and an environment whose api is signed by its own authority adds
    /// that authority through the agent's ConfigMap.
    pub fn new(config: &Config) -> Result<Pusher> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if let Some(pem) = &config.api_ca_pem {
            let pem = one_line_to_pem(&String::from_utf8_lossy(pem));
            let mut added = 0;
            for certificate in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                let certificate = certificate.context("api-ca.pem holds something that is not a certificate")?;
                roots
                    .add(certificate)
                    .context("api-ca.pem holds a certificate that cannot be used as an authority")?;
                added += 1;
            }
            if added == 0 {
                bail!("api-ca.pem holds no certificate");
            }
        }
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();

        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .timeout(TIMEOUT)
            .user_agent(format!("dashboard-kaptain-agent/{}", config.version))
            .build()
            .context("could not set up the connection to the api")?;

        Ok(Pusher {
            client,
            url: format!(
                "{}/api/v1/ingest/environments/{}/reports",
                config.api_url, config.namespace
            ),
            token: config.token.clone(),
            edge_key: config.edge_key.clone(),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Send one report. Anything but a success answer is an error, with what
    /// the api said.
    pub async fn push(&self, report: &Report) -> Result<()> {
        let mut request = self.client.post(&self.url).bearer_auth(&self.token);
        if let Some(key) = &self.edge_key {
            request = request.header(EDGE_KEY_HEADER, key);
        }
        let response = request.json(report).send().await.context("could not reach the api")?;
        let status = response.status();
        // The api's one answer to an agent it will not let in. It does not
        // say why: its own log does.
        if status == reqwest::StatusCode::IM_A_TEAPOT {
            bail!(
                "the api would not let this agent in. Check that the token is this environment's and that the \
                 dashboard expects an environment of this name. The api's log says which"
            );
        }
        if !status.is_success() {
            let said = response.text().await.unwrap_or_default();
            let said: String = said.chars().take(300).collect();
            bail!("the api answered {status}: {said}");
        }
        Ok(())
    }
}

/// Put a certificate that reached the agent on one line back into lines.
///
/// The authority comes through a token in a ConfigMap, and a value set that
/// way can lose its line breaks: they arrive as spaces, or as the two
/// characters backslash and n. PEM needs its markers and its body on lines
/// of their own. Text that already has its lines comes through unchanged.
fn one_line_to_pem(text: &str) -> String {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let text = text.replace("\\n", "\n");
    let mut pem = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find(BEGIN) {
        let after = &rest[start + BEGIN.len()..];
        let Some(end) = after.find(END) else {
            break;
        };
        pem.push_str(BEGIN);
        pem.push('\n');
        for piece in after[..end].split_whitespace() {
            pem.push_str(piece);
            pem.push('\n');
        }
        pem.push_str(END);
        pem.push('\n');
        rest = &after[end + END.len()..];
    }
    pem
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINES: &str = "-----BEGIN CERTIFICATE-----\nAAAA\nBBBB\n-----END CERTIFICATE-----\n";

    #[test]
    fn a_certificate_with_its_lines_is_left_as_it_is() {
        assert_eq!(one_line_to_pem(LINES), LINES);
    }

    #[test]
    fn line_breaks_that_became_spaces_are_put_back() {
        assert_eq!(
            one_line_to_pem("-----BEGIN CERTIFICATE----- AAAA BBBB -----END CERTIFICATE-----"),
            LINES
        );
    }

    #[test]
    fn line_breaks_that_became_backslash_n_are_put_back() {
        assert_eq!(
            one_line_to_pem("-----BEGIN CERTIFICATE-----\\nAAAA\\nBBBB\\n-----END CERTIFICATE-----\\n"),
            LINES
        );
    }

    #[test]
    fn two_certificates_stay_two() {
        let both = format!("{} {}", LINES.replace('\n', " "), LINES.replace('\n', " "));
        assert_eq!(one_line_to_pem(&both), format!("{LINES}{LINES}"));
    }

    #[test]
    fn text_that_holds_no_certificate_gives_nothing() {
        assert_eq!(one_line_to_pem("none"), "");
    }
}
