use rama_core::error::BoxError;
use rama_core::error::ErrorExt as _;
use rama_core::extensions::ExtensionsRef;
use rama_net::Protocol;
use rama_net::address::Host;
use rama_net::address::HostWithOptPort;
use rama_net::address::HostWithPort;
use rama_net::forwarded::Forwarded;
use rama_net::uri::Uri;
use rama_tls_rustls::types::SecureTransport;
use rama_tls_rustls::types::client::ClientHelloExtension;
use std::io;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;
use tokio::io::ReadBuf;

pub(crate) use rama_core::error::extra::OpaqueError;
pub(crate) use rama_net::client::ConnectorTarget as ProxyTarget;
pub(crate) use rama_net::client::Request as TcpRequest;
pub(crate) use rama_net::proxy::IoForwardService;

pub(crate) trait OpaqueErrorCompat {
    fn from_display(value: impl std::fmt::Display) -> Self;
}

impl OpaqueErrorCompat for rama_core::error::extra::OpaqueError {
    fn from_display(value: impl std::fmt::Display) -> Self {
        BoxError::from(std::io::Error::other(value.to_string())).into_opaque_error()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequestContext {
    pub(crate) http_version: rama_http::Version,
    pub(crate) protocol: Protocol,
    pub(crate) authority: HostWithOptPort,
}

impl RequestContext {
    pub(crate) fn try_from_request<B>(req: &rama_http::Request<B>) -> Result<Self, OpaqueError> {
        let extensions = req.extensions();
        let uri = req.uri();
        let protocol = uri
            .scheme()
            .cloned()
            .or_else(|| extensions.get_ref::<Protocol>().cloned())
            .or_else(|| {
                extensions
                    .get_ref::<Forwarded>()
                    .and_then(Forwarded::client_proto)
                    .map(Into::into)
            })
            .unwrap_or_else(|| {
                if extensions.contains::<SecureTransport>() {
                    Protocol::HTTPS
                } else {
                    Protocol::HTTP
                }
            });
        let default_port = uri
            .port_u16()
            .or_else(|| protocol.default_port())
            .unwrap_or(Protocol::HTTP_DEFAULT_PORT);

        let authority = uri
            .host_str()
            .and_then(|host| Host::try_from(host.as_ref()).ok())
            .map(|host| HostWithOptPort::from((host, default_port)))
            .or_else(|| {
                extensions.get_ref::<ProxyTarget>().and_then(|target| {
                    target
                        .0
                        .host
                        .clone()
                        .try_into_domain()
                        .ok()
                        .map(|_| target.0.clone().into())
                })
            })
            .or_else(|| {
                extensions
                    .get_ref::<SecureTransport>()
                    .and_then(|transport| transport.client_hello())
                    .and_then(|hello| {
                        hello
                            .extensions()
                            .iter()
                            .find_map(|extension| match extension {
                                ClientHelloExtension::ServerName(domain) => domain.clone(),
                                _ => None,
                            })
                    })
                    .map(|domain| HostWithOptPort::from((Host::from(domain), default_port)))
            })
            .or_else(|| {
                extensions.get_ref::<Forwarded>().and_then(|forwarded| {
                    forwarded.client_host().map(|authority| {
                        authority
                            .0
                            .clone()
                            .into_host_with_port_or(default_port)
                            .into()
                    })
                })
            })
            .or_else(|| {
                req.headers()
                    .get(rama_http::header::HOST)
                    .and_then(|value| HostWithOptPort::try_from(value.as_bytes()).ok())
            })
            .ok_or_else(|| OpaqueError::from_static_str("request has no authority"))?;

        let http_version = extensions
            .get_ref::<Forwarded>()
            .and_then(Forwarded::client_version)
            .map(|version| match version.to_string().as_str() {
                "0.9" => rama_http::Version::HTTP_09,
                "1.0" => rama_http::Version::HTTP_10,
                "1.1" => rama_http::Version::HTTP_11,
                "2" => rama_http::Version::HTTP_2,
                "3" => rama_http::Version::HTTP_3,
                _ => req.version(),
            })
            .unwrap_or_else(|| req.version());

        Ok(Self {
            http_version,
            protocol,
            authority,
        })
    }

    #[must_use]
    pub(crate) fn host_with_port(&self) -> HostWithPort {
        self.authority.clone().into_host_with_port_or(
            self.protocol
                .default_port()
                .unwrap_or(Protocol::HTTP_DEFAULT_PORT),
        )
    }

    pub(crate) fn authority_has_default_port(&self) -> bool {
        self.authority.port.as_u16() == self.protocol.default_port()
    }
}

/// Replay bytes consumed while detecting a tunnel protocol, then pass through I/O.
pub(crate) struct PeekStream<P, S> {
    done_peek: bool,
    peek: P,
    inner: S,
}

impl<P, S> PeekStream<P, S> {
    pub(crate) fn new(peek: P, inner: S) -> Self {
        Self {
            done_peek: false,
            peek,
            inner,
        }
    }
}

impl<P, S: ExtensionsRef> ExtensionsRef for PeekStream<P, S> {
    fn extensions(&self) -> &rama_core::extensions::Extensions {
        self.inner.extensions()
    }
}

impl<P: AsyncRead + Unpin, S: AsyncRead + Unpin> AsyncRead for PeekStream<P, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.as_mut().get_mut();
        if !this.done_peek {
            let filled = buf.filled().len();
            match Pin::new(&mut this.peek).poll_read(cx, buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Ready(Ok(())) if buf.filled().len() > filled => return Poll::Ready(Ok(())),
                Poll::Ready(Ok(())) => this.done_peek = true,
            }
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<P: Unpin, S: AsyncWrite + Unpin> AsyncWrite for PeekStream<P, S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
