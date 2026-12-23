//! 以 Schannel 進行交握，再用 rustls 的驗證器檢查憑證。
//!
//! 交握時先不檢查憑證鏈，但在檢查通過之前不會把連線交給呼叫端，因此不會送出任何帳號資料；
//! 伺服器持有私鑰的證明仍由 Schannel 在交握中驗證。

use std::io;
use std::net::IpAddr;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio_native_tls::native_tls::{Protocol, TlsConnector};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};

use crate::rustls_verifier::strict_verifier;
use crate::{CertificateValidation, CertificateValidationCallback};

pub type TlsStream<S> = tokio_native_tls::TlsStream<S>;

pub async fn upgrade<S>(stream: S, server_name: &str) -> io::Result<(TlsStream<S>, x509_cert::Certificate)>
where
    S: Unpin + AsyncRead + AsyncWrite,
{
    upgrade_with_certificate_validation(stream, server_name, CertificateValidation::default()).await
}

/// The dangerous policy is intended only for controlled development and test environments.
pub async fn upgrade_with_certificate_validation<S>(
    stream: S,
    server_name: &str,
    certificate_validation: CertificateValidation,
) -> io::Result<(TlsStream<S>, x509_cert::Certificate)>
where
    S: Unpin + AsyncRead + AsyncWrite,
{
    let (stream, der) = handshake(stream, server_name).await?;
    if certificate_validation == CertificateValidation::Strict {
        verify(&der, server_name)?.map_err(io::Error::other)?;
    }
    finish(stream, &der).await
}

pub async fn upgrade_with_certificate_validation_callback<S>(
    stream: S,
    server_name: &str,
    callback: CertificateValidationCallback,
) -> io::Result<(TlsStream<S>, x509_cert::Certificate)>
where
    S: Unpin + AsyncRead + AsyncWrite,
{
    upgrade_with_certificate_validation_callback_for_endpoint(stream, server_name, server_name, callback).await
}

/// On validation failure, invokes `callback` with `endpoint` so callers can scope
/// certificate exceptions to the configured connection endpoint.
pub async fn upgrade_with_certificate_validation_callback_for_endpoint<S>(
    stream: S,
    server_name: &str,
    endpoint: &str,
    callback: CertificateValidationCallback,
) -> io::Result<(TlsStream<S>, x509_cert::Certificate)>
where
    S: Unpin + AsyncRead + AsyncWrite,
{
    let (stream, der) = handshake(stream, server_name).await?;
    if let Err(error) = verify(&der, server_name)?
        && !callback(&der, endpoint, &error.to_string())
    {
        return Err(io::Error::other(error));
    }
    finish(stream, &der).await
}

async fn handshake<S>(stream: S, server_name: &str) -> io::Result<(TlsStream<S>, Vec<u8>)>
where
    S: Unpin + AsyncRead + AsyncWrite,
{
    let connector = TlsConnector::builder()
        .min_protocol_version(Some(Protocol::Tlsv12))
        // 憑證由 `verify` 檢查
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .use_sni(server_name.parse::<IpAddr>().is_err())
        .build()
        .map_err(io::Error::other)?;
    let stream = tokio_native_tls::TlsConnector::from(connector)
        .connect(server_name, stream)
        .await
        .map_err(io::Error::other)?;
    let der = stream
        .get_ref()
        .peer_certificate()
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("peer certificate is missing"))?
        .to_der()
        .map_err(io::Error::other)?;
    Ok((stream, der))
}

/// 外層錯誤表示無法進行驗證，內層錯誤表示憑證不受信任。
fn verify(der: &[u8], server_name: &str) -> io::Result<Result<(), tokio_rustls::rustls::Error>> {
    let name = ServerName::try_from(server_name.to_owned()).map_err(io::Error::other)?;
    let verifier = strict_verifier()?;
    Ok(verifier
        .verify_server_cert(&CertificateDer::from(der), &[], &name, &[], UnixTime::now())
        .map(drop))
}

async fn finish<S>(mut stream: TlsStream<S>, der: &[u8]) -> io::Result<(TlsStream<S>, x509_cert::Certificate)>
where
    S: Unpin + AsyncRead + AsyncWrite,
{
    use x509_cert::der::Decode as _;

    stream.flush().await?;
    Ok((stream, x509_cert::Certificate::from_der(der).map_err(io::Error::other)?))
}

/// Schannel 不透過此介面提供協商結果。
pub fn negotiated<S>(_stream: &TlsStream<S>) -> crate::NegotiatedTls {
    crate::NegotiatedTls::default()
}
