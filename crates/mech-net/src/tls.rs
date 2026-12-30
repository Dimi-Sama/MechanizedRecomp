//! Encrypted connections to servers that sign their own certificates.
//!
//! Nobody vouches for such a certificate, so its fingerprint is known beforehand. Any other one is refused: whoever sits
//! between the player and the server would get the password otherwise.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The SHA-256 of a server's certificate.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Certificate(pub [u8; 32]);

impl Certificate {
    /// 64 digits, with or without colons.
    pub fn parse(text: &str) -> Option<Certificate> {
        let digits: Vec<u8> = text
            .trim()
            .chars()
            .filter(|c| *c != ':')
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect::<Option<_>>()?;
        let bytes: Vec<u8> = digits.chunks(2).map(|d| d[0] << 4 | d.get(1).unwrap_or(&0)).collect();
        (digits.len() == 64).then(|| Certificate(bytes.try_into().unwrap()))
    }
}

#[derive(Debug)]
struct Known {
    certificate: Certificate,
    crypto: Arc<CryptoProvider>,
}
impl ServerCertVerifier for Known {
    fn verify_server_cert(
        &self,
        theirs: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let theirs = Certificate(Sha256::digest(theirs).into());
        if theirs == self.certificate {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure))
        }
    }
    // That the server has the key of the certificate is checked as always.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(message, cert, dss, &self.crypto.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, dss, &self.crypto.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.crypto.signature_verification_algorithms.supported_schemes()
    }
}

pub fn client(host: &str, certificate: Certificate) -> Result<ClientConnection, String> {
    // Its successor has keys against quantum computers, but needs a compiler for C that the build for the PS5 does not have.
    #[allow(deprecated)]
    let crypto = Arc::new(ring::default_provider());
    let config = ClientConfig::builder_with_provider(crypto.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Known { certificate, crypto }))
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_string()).map_err(|_| format!("{host} is not the name of a server"))?;
    ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())
}
