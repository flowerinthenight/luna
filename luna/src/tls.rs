use anyhow::{Result, anyhow, bail};
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer},
    server::WebPkiClientVerifier,
};
use std::{fs::File, io::BufReader, sync::Arc};
use tokio_rustls::TlsAcceptor;

fn read_certs_pem(path: &str, flag: &str) -> Result<Vec<CertificateDer<'static>>> {
    if path.trim().is_empty() {
        bail!("{flag} cannot be empty");
    }
    let file = File::open(path).map_err(|e| anyhow!("failed to open {flag} file '{path}': {e}"))?;
    let mut reader = BufReader::new(file);
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| anyhow!("failed to parse {flag} PEM file '{path}': {e}"))?;
    if certs.is_empty() {
        bail!("no certificates found in {flag} file '{path}'");
    }
    Ok(certs)
}

fn read_private_key_pem(path: &str, flag: &str) -> Result<PrivateKeyDer<'static>> {
    if path.trim().is_empty() {
        bail!("{flag} cannot be empty");
    }
    let file = File::open(path).map_err(|e| anyhow!("failed to open {flag} file '{path}': {e}"))?;
    let mut reader = BufReader::new(file);
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|e| anyhow!("failed to parse {flag} PEM file '{path}': {e}"))?
        .ok_or_else(|| anyhow!("no private key found in {flag} file '{path}'"))?;
    Ok(key)
}

/// Validates TLS flags and loads PEM files into a `TlsAcceptor`. Returns
/// `Ok(None)` when all three flags are omitted so plaintext mode stays unchanged.
pub fn build_tls_acceptor(
    cert_path: Option<&str>,
    key_path: Option<&str>,
    client_ca_path: Option<&str>,
) -> Result<Option<TlsAcceptor>> {
    let (cert_path, key_path) = match (cert_path, key_path, client_ca_path) {
        (None, None, None) => return Ok(None),
        (None, None, Some(_)) => bail!("--tls-client-ca requires both --tls-cert and --tls-key"),
        (Some(_), None, _) => bail!("--tls-cert requires --tls-key"),
        (None, Some(_), _) => bail!("--tls-key requires --tls-cert"),
        (Some(c), Some(k), _) => (c, k),
    };

    let certs = read_certs_pem(cert_path, "--tls-cert")?;
    let key = read_private_key_pem(key_path, "--tls-key")?;

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow!("failed to configure TLS protocol versions: {e}"))?;

    let builder = if let Some(ca_path) = client_ca_path {
        let ca_certs = read_certs_pem(ca_path, "--tls-client-ca")?;
        let mut roots = RootCertStore::empty();
        let (added, ignored) = roots.add_parsable_certificates(ca_certs);
        if added == 0 || ignored > 0 {
            bail!("invalid --tls-client-ca file '{ca_path}': added={added}, ignored={ignored}");
        }
        let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|e| anyhow!("failed to build mTLS client verifier from '{ca_path}': {e}"))?;
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    };

    let config = builder
        .with_single_cert(certs, key)
        .map_err(|e| anyhow!("failed to configure TLS certificate/key pair: {e}"))?;

    Ok(Some(TlsAcceptor::from(Arc::new(config))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, KeyUsagePurpose};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("luna-tls-unit-{label}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_test_pki(dir: &std::path::Path) -> (String, String, String) {
        let ca_key = KeyPair::generate().expect("ca key");
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca_cert = ca_params.self_signed(&ca_key).expect("ca cert");

        let server_key = KeyPair::generate().expect("server key");
        let server_params =
            CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()]).expect("server params");
        let server_cert = server_params
            .signed_by(&server_key, &ca_cert, &ca_key)
            .expect("server cert");

        let ca_path = dir.join("ca.pem");
        let cert_path = dir.join("server.pem");
        let key_path = dir.join("server.key");
        fs::write(&ca_path, ca_cert.pem()).expect("write ca");
        fs::write(&cert_path, server_cert.pem()).expect("write cert");
        fs::write(&key_path, server_key.serialize_pem()).expect("write key");

        (
            cert_path.to_string_lossy().into_owned(),
            key_path.to_string_lossy().into_owned(),
            ca_path.to_string_lossy().into_owned(),
        )
    }

    #[test]
    fn build_tls_acceptor_returns_none_when_all_omitted() {
        assert!(build_tls_acceptor(None, None, None).unwrap().is_none());
    }

    #[test]
    fn build_tls_acceptor_rejects_partial_flag_combinations() {
        let err = build_tls_acceptor(Some("cert.pem"), None, None)
            .err()
            .expect("expected error");
        assert!(err.to_string().contains("--tls-key"), "unexpected err: {err}");

        let err = build_tls_acceptor(None, Some("key.pem"), None)
            .err()
            .expect("expected error");
        assert!(err.to_string().contains("--tls-cert"), "unexpected err: {err}");

        let err = build_tls_acceptor(None, None, Some("ca.pem"))
            .err()
            .expect("expected error");
        assert!(
            err.to_string().contains("--tls-cert") && err.to_string().contains("--tls-key"),
            "unexpected err: {err}"
        );
    }

    #[test]
    fn build_tls_acceptor_rejects_missing_and_invalid_pem_files() {
        let dir = temp_dir("invalid");
        let missing = dir.join("missing.pem");
        let missing_s = missing.to_str().unwrap();

        let err = build_tls_acceptor(Some(missing_s), Some(missing_s), None)
            .err()
            .expect("expected missing error");
        assert!(err.to_string().contains("failed to open"), "unexpected err: {err}");

        let bad_cert = dir.join("bad-cert.pem");
        let bad_key = dir.join("bad-key.pem");
        fs::write(&bad_cert, b"not a pem cert").expect("write bad cert");
        fs::write(&bad_key, b"not a pem key").expect("write bad key");

        let err = build_tls_acceptor(Some(bad_cert.to_str().unwrap()), Some(bad_key.to_str().unwrap()), None)
            .err()
            .expect("expected invalid cert error");
        assert!(err.to_string().contains("no certificates"), "unexpected err: {err}");

        let (cert, key, _ca) = write_test_pki(&dir);
        let err = build_tls_acceptor(Some(&cert), Some(bad_key.to_str().unwrap()), None)
            .err()
            .expect("expected invalid key error");
        assert!(err.to_string().contains("no private key"), "unexpected err: {err}");

        let err = build_tls_acceptor(Some(&cert), Some(&key), Some(bad_cert.to_str().unwrap()))
            .err()
            .expect("expected invalid ca error");
        assert!(err.to_string().contains("no certificates"), "unexpected err: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_tls_acceptor_loads_server_tls_and_mtls() {
        let dir = temp_dir("valid");
        let (cert, key, ca) = write_test_pki(&dir);

        assert!(build_tls_acceptor(Some(&cert), Some(&key), None).unwrap().is_some());
        assert!(
            build_tls_acceptor(Some(&cert), Some(&key), Some(&ca))
                .unwrap()
                .is_some()
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
