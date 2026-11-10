//! rustls verifiers that pin certificate fingerprints instead of walking a
//! CA chain. Handshake signatures are still verified against the pinned
//! certificate's key, so presenting someone else's certificate fails.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
};

use crate::identity::{AuthorizedClients, Fingerprint};

fn algs() -> WebPkiSupportedAlgorithms { crate::provider().signature_verification_algorithms }

/// Client side: the server's cert must hash to `pin`.
#[derive(Debug)]
pub struct PinnedServer {
    pub pin: Fingerprint,
    /// The fingerprint actually presented when it didn't match (error reporting).
    pub mismatch: Mutex<Option<Fingerprint>>,
    algs: WebPkiSupportedAlgorithms,
}

impl PinnedServer {
    pub fn new(pin: Fingerprint) -> Arc<Self> { Arc::new(Self { pin, mismatch: Mutex::new(None), algs: algs() }) }
}

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let got = Fingerprint::of(end_entity);
        if got == self.pin {
            Ok(ServerCertVerified::assertion())
        } else {
            *self.mismatch.lock().unwrap() = Some(got);
            Err(Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure))
        }
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(m, c, d, &self.algs)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(m, c, d, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.algs.supported_schemes() }
}

/// Which client certificates the daemon accepts.
#[derive(Debug, Clone)]
pub enum ClientAuth {
    /// The `authorized_clients` file, re-read on every handshake (pair/revoke
    /// without a restart).
    File(PathBuf),
    /// A fixed set (tests).
    Set(BTreeSet<Fingerprint>),
    /// The daemon: `authorized_clients` in this QUIC dir, and, while a pairing
    /// token is live ([`crate::pairing::PairTokens::any_live`]), unpaired
    /// certs too: the daemon then holds them to `pair.claim` ([`ClientAuth::authorized`]).
    Pairing(PathBuf),
}

impl ClientAuth {
    /// Admitted to the TLS handshake.
    pub fn allows(&self, fp: &Fingerprint) -> bool {
        match self {
            ClientAuth::Pairing(dir) => self.authorized(fp) || crate::pairing::PairTokens::any_live(dir),
            _ => self.authorized(fp),
        }
    }

    /// Pinned (a full client, not just admitted to pair).
    pub fn authorized(&self, fp: &Fingerprint) -> bool {
        let file = match self {
            ClientAuth::Set(s) => return s.contains(fp),
            ClientAuth::File(p) => p.clone(),
            ClientAuth::Pairing(dir) => AuthorizedClients::path(dir),
        };
        match AuthorizedClients::load(&file) {
            Ok(a) => a.contains(fp),
            Err(e) => {
                tracing::warn!("{}: {e}; rejecting client", file.display());
                false
            }
        }
    }
}

/// Server side: a client certificate is mandatory and must be authorized.
#[derive(Debug)]
pub struct PinnedClients {
    pub auth: ClientAuth,
    algs: WebPkiSupportedAlgorithms,
}

impl PinnedClients {
    pub fn new(auth: ClientAuth) -> Arc<Self> { Arc::new(Self { auth, algs: algs() }) }
}

impl ClientCertVerifier for PinnedClients {
    fn offer_client_auth(&self) -> bool { true }

    fn client_auth_mandatory(&self) -> bool { true }

    fn root_hint_subjects(&self) -> &[DistinguishedName] { &[] }

    fn verify_client_cert(&self, end_entity: &CertificateDer<'_>, _i: &[CertificateDer<'_>], _now: UnixTime) -> Result<ClientCertVerified, Error> {
        let fp = Fingerprint::of(end_entity);
        if self.auth.allows(&fp) {
            Ok(ClientCertVerified::assertion())
        } else {
            tracing::warn!(client = %fp, "QUIC: unpaired client certificate rejected (pair it: mmuxd quic-pair --authorize {fp})");
            Err(Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure))
        }
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(m, c, d, &self.algs)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(m, c, d, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.algs.supported_schemes() }
}
