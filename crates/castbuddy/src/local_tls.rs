//! The certificate on MediaMTX's own web ports, HLS (:8888) and WebRTC (:8889).
//!
//! Programs on this machine need no password there, and that includes every
//! website open in a browser on it: a site that points its own name at
//! 127.0.0.1 (DNS rebinding) is same-origin with these ports and could watch
//! the stream or go live itself. MediaMTX does not look at the name, and not
//! every browser asks before it lets a website do this. But no browser talks
//! HTTPS to a server whose certificate it does not trust, and this one is new
//! on every start and trusted by nobody but CastBuddy.

use std::net::{Ipv4Addr, Ipv6Addr};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair as _, ECDSA_P256_SHA256_ASN1_SIGNING as P256};

use crate::config::MediaMtxConfig;
use crate::files::write_private;

pub struct LocalTls {
    /// X.509, DER encoded.
    pub certificate: Vec<u8>,
    /// PKCS #8, DER encoded.
    key: Vec<u8>,
}

/// True if a listener bound to `host` gets the certificate: it then only
/// answers to CastBuddy. On any other address it was opened on purpose, for
/// players that have to work without knowing this certificate.
pub fn covers(host: &str) -> bool {
    let host = host.trim().trim_matches(['[', ']']);
    host.is_empty() || ["localhost", "127.0.0.1", "::1"].contains(&host)
}

impl LocalTls {
    pub fn new() -> Self {
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::generate_pkcs8(&P256, &rng).expect("the system has random numbers");
        let pair = EcdsaKeyPair::from_pkcs8(&P256, key.as_ref(), &rng).expect("a new key is valid");
        let body = certificate_body(pair.public_key().as_ref());
        let signature = pair
            .sign(&rng, &body)
            .expect("the system has random numbers");
        Self {
            certificate: der(
                SEQUENCE,
                &[
                    &body,
                    &der(SEQUENCE, &[ECDSA_WITH_SHA256]),
                    &der(BIT_STRING, &[&[0], signature.as_ref()]),
                ],
            ),
            key: key.as_ref().to_vec(),
        }
    }

    /// Put both files where MediaMTX's config says they are.
    pub fn save(&self, mt: &MediaMtxConfig) -> Result<(), String> {
        let [certificate, key] = mt.web_tls_files();
        for (path, kind, contents) in [
            (certificate, "CERTIFICATE", &self.certificate),
            (key, "PRIVATE KEY", &self.key),
        ] {
            write_private(path.as_ref(), &pem(kind, contents))
                .map_err(|e| format!("cannot write {path}: {e}"))?;
        }
        Ok(())
    }
}

fn pem(kind: &str, contents: &[u8]) -> String {
    let base64 = STANDARD.encode(contents);
    let lines: Vec<&str> = base64
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).expect("base64 is ASCII"))
        .collect();
    format!(
        "-----BEGIN {kind}-----\n{}\n-----END {kind}-----\n",
        lines.join("\n")
    )
}

// A certificate (RFC 5280) is a tree of DER elements.
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const UTF8_STRING: u8 = 0x0c;
const UTC_TIME: u8 = 0x17;
const GENERALIZED_TIME: u8 = 0x18;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const VERSION: u8 = 0xa0;
const EXTENSIONS: u8 = 0xa3;
const DNS_NAME: u8 = 0x82;
const IP_ADDRESS: u8 = 0x87;

// Object identifiers, complete with type and length.
const COMMON_NAME: &[u8] = b"\x06\x03\x55\x04\x03";
const SUBJECT_ALT_NAME: &[u8] = b"\x06\x03\x55\x1d\x11";
const EC_PUBLIC_KEY: &[u8] = b"\x06\x07\x2a\x86\x48\xce\x3d\x02\x01";
const PRIME256V1: &[u8] = b"\x06\x08\x2a\x86\x48\xce\x3d\x03\x01\x07";
const ECDSA_WITH_SHA256: &[u8] = b"\x06\x08\x2a\x86\x48\xce\x3d\x04\x03\x02";

/// One element: type, length, contents.
fn der(kind: u8, contents: &[&[u8]]) -> Vec<u8> {
    let contents = contents.concat();
    let mut out = vec![kind];
    match contents.len() {
        n @ 0..=0x7f => out.push(n as u8),
        n @ 0x80..=0xff => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(contents);
    out
}

/// Everything that gets signed.
fn certificate_body(public_key: &[u8]) -> Vec<u8> {
    let mut serial: [u8; 16] = rand::random();
    serial[0] = serial[0] & 0x3f | 0x40; // positive, without leading zeros
    let castbuddy = der(UTF8_STRING, &[b"CastBuddy"]);
    let name = der(
        SEQUENCE,
        &[&der(SET, &[&der(SEQUENCE, &[COMMON_NAME, &castbuddy])])],
    );
    let names = der(
        SEQUENCE,
        &[
            &der(DNS_NAME, &[b"localhost"]),
            &der(IP_ADDRESS, &[&Ipv4Addr::LOCALHOST.octets()]),
            &der(IP_ADDRESS, &[&Ipv6Addr::LOCALHOST.octets()]),
        ],
    );
    der(
        SEQUENCE,
        &[
            &der(VERSION, &[&der(INTEGER, &[&[2]])]), // counted from 0: X.509 v3
            &der(INTEGER, &[&serial]),
            &der(SEQUENCE, &[ECDSA_WITH_SHA256]),
            &name,
            // Always valid: some small computers have no clock when they start.
            &der(
                SEQUENCE,
                &[
                    &der(UTC_TIME, &[b"700101000000Z"]),
                    &der(GENERALIZED_TIME, &[b"99991231235959Z"]),
                ],
            ),
            &name,
            &der(
                SEQUENCE,
                &[
                    &der(SEQUENCE, &[EC_PUBLIC_KEY, PRIME256V1]),
                    &der(BIT_STRING, &[&[0], public_key]),
                ],
            ),
            &der(
                EXTENSIONS,
                &[&der(
                    SEQUENCE,
                    &[&der(
                        SEQUENCE,
                        &[SUBJECT_ALT_NAME, &der(OCTET_STRING, &[&names])],
                    )],
                )],
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls::{pki_types, ServerConfig};
    use tokio_rustls::TlsAcceptor;

    use super::*;

    /// Answers every request with "ok", over HTTPS with this certificate.
    // `ring` is outdated for its lack of post-quantum algorithms, but it is what
    // reqwest uses as well, and nobody can listen in on this machine.
    #[allow(deprecated)]
    async fn serve(tls: &LocalTls) -> std::net::SocketAddr {
        let key = pki_types::PrivatePkcs8KeyDer::from(tls.key.clone());
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![tls.certificate.clone().into()], key.into())
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                if let Ok(mut stream) = acceptor.accept(tcp).await {
                    let _ = stream.read(&mut [0; 1024]).await;
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                        .await;
                    let _ = stream.shutdown().await;
                }
            }
        });
        addr
    }

    #[tokio::test]
    async fn only_castbuddy_trusts_the_certificate() {
        // Several, because their length differs with the signature.
        for _ in 0..20 {
            let tls = LocalTls::new();
            let addr = serve(&tls).await;
            let client = |trusted: Option<&LocalTls>| {
                let mut client = reqwest::Client::builder()
                    .no_proxy()
                    .resolve("localhost", addr)
                    .resolve("evil.example", addr);
                if let Some(tls) = trusted {
                    let own = reqwest::Certificate::from_der(&tls.certificate).unwrap();
                    client = client.add_root_certificate(own);
                }
                client.build().unwrap()
            };
            let get = |client: reqwest::Client, host: &str| {
                client
                    .get(format!("https://{host}:{}/", addr.port()))
                    .send()
            };
            for host in ["127.0.0.1", "localhost"] {
                let resp = get(client(Some(&tls)), host).await.unwrap();
                assert_eq!(resp.text().await.unwrap(), "ok", "{host}");
                // What a browser sees, and CastBuddy after its next start.
                assert!(get(client(None), host).await.is_err(), "{host}");
                let next = LocalTls::new();
                assert!(get(client(Some(&next)), host).await.is_err(), "{host}");
            }
            // The certificate is not good for any other name.
            assert!(get(client(Some(&tls)), "evil.example").await.is_err());
        }
    }

    #[test]
    fn pem_lines_have_the_usual_length() {
        let text = pem("CERTIFICATE", &[7; 100]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "-----BEGIN CERTIFICATE-----");
        assert_eq!(lines[1].len(), 64);
        assert_eq!(*lines.last().unwrap(), "-----END CERTIFICATE-----");
        assert!(text.ends_with('\n'));
        let base64 = lines[1..lines.len() - 1].concat();
        assert_eq!(STANDARD.decode(base64).unwrap(), [7; 100]);
    }
}
