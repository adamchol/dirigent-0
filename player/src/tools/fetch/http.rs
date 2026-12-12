//! A new, proxy-free client for each hop. Resolve once, reject mixed answers,
//! and pin the approved addresses while keeping the hostname for TLS and Host.
use std::net::IpAddr;

use anyhow::{bail, ensure, Context};
use percent_encoding::percent_decode_str;
use reqwest::{header, Client, Response};
use url::{Host, Url};

use crate::secrets::Secrets;

pub const MAX_BYTES: usize = 10 * 1024 * 1024;

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !matches!(
            v4.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 168, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [168, 63, 129, 16]
        ), // Azure platform endpoint
        // Global unicast only; exclude protocol assignments, documentation and 6to4.
        IpAddr::V6(v6) => {
            matches!(v6.segments()[0], 0x2000..=0x3fff)
                && !matches!(
                    v6.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}

fn check_secrets(text: &str, secrets: &Secrets) -> anyhow::Result<()> {
    let decoded = percent_decode_str(text).decode_utf8_lossy();
    ensure!(
        !secrets
            .current()
            .values()
            .any(|s| !s.is_empty() && (text.contains(s) || decoded.contains(s))),
        "URL contains a session secret"
    );
    Ok(())
}

async fn client(url: &Url, secrets: &Secrets) -> anyhow::Result<Client> {
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none(),
        "Expected a public HTTP(S) URL without credentials"
    );
    check_secrets(url.as_str(), secrets)?;
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    let allowed = match url.host().context("URL has no host")? {
        Host::Domain(host) => {
            let port = url.port_or_known_default().context("Missing port")?;
            let addresses: Vec<_> = tokio::net::lookup_host((host, port))
                .await
                .context("DNS lookup failed")?
                .collect();
            ensure!(!addresses.is_empty(), "No addresses for host");
            builder = builder.resolve_to_addrs(host, &addresses);
            addresses.iter().all(|a| public(a.ip()))
        }
        Host::Ipv4(ip) => public(ip.into()),
        Host::Ipv6(ip) => public(ip.into()),
    };
    ensure!(allowed, "WebFetch only allows public addresses");
    Ok(builder.build()?)
}

pub async fn get(input: &str, secrets: &Secrets) -> anyhow::Result<Response> {
    check_secrets(input, secrets)?;
    let mut url = Url::parse(input).context("Invalid URL")?;
    for hop in 0..=5 {
        ensure!(url.as_str().len() <= 8192, "URL too long");
        let response = client(&url, secrets)
            .await?
            .get(url.clone())
            .header(header::ACCEPT, "text/markdown, text/html;q=0.9, */*;q=0.1")
            .header(header::USER_AGENT, "Dirigent-WebFetch")
            .send()
            .await
            .map_err(|e| e.without_url())?;
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        ensure!(hop < 5, "More than five redirects");
        let location = response
            .headers()
            .get(header::LOCATION)
            .context("Missing redirect location")?
            .to_str()?;
        url = url.join(location).context("Invalid redirect")?;
    }
    unreachable!()
}

pub async fn body(mut response: Response) -> anyhow::Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        bail!("Response exceeds 10 MiB");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.context("Reading response failed")? {
        ensure!(
            bytes.len() + chunk.len() <= MAX_BYTES,
            "Response exceeds 10 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn policy_applies_to_redirect_targets_and_encoded_secrets() {
        let (_, secrets) = Secrets::channel(&[("KEY", "private-value")]);
        let start = Url::parse("https://example.org").unwrap();
        for target in [
            "file:///etc/hosts",
            "//user:pass@example.org/",
            "//127.1",
            "//0x7f000001",
            "//169.254.169.254",
            "//10.0.0.1",
            "//100.64.0.1",
            "//192.168.1.1",
            "//172.22.0.1",
            "//[::1]",
            "//[::ffff:127.0.0.1]",
            "//[fc00::1]",
            "//[fe80::a]",
            "//[64:ff9b::a00:1]",
            "/?key=private%2Dvalue",
        ] {
            assert!(
                client(&start.join(target).unwrap(), &secrets)
                    .await
                    .is_err(),
                "{target}"
            );
        }
        assert!(public("1.1.1.1".parse().unwrap()));
        assert!(public("2606:4700:4700::1111".parse().unwrap()));
    }

    #[tokio::test]
    async fn oversized_body_is_rejected_even_without_length() {
        let response = http::Response::new(vec![b'x'; MAX_BYTES + 1]);
        assert!(body(response.into()).await.is_err());
    }
}
