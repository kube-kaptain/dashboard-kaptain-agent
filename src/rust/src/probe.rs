//! The one test the agent makes of a Service: whether it takes a connection.
//!
//! A TCP connection is opened and closed again. Nothing is sent, so the
//! application behind it is never asked to do anything. It is not a call.

use std::time::Duration;
use tokio::net::TcpStream;

/// How long to wait for the connection before calling it timed out.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Open a connection and close it. The answer is one of the results a
/// report can carry: connected, refused or timed-out.
pub async fn connect(address: &str, port: u16) -> &'static str {
    match tokio::time::timeout(TIMEOUT, TcpStream::connect((address, port))).await {
        Ok(Ok(stream)) => {
            drop(stream);
            "connected"
        }
        // Refused outright, or no way there at all: either way the answer
        // came back, and it was no.
        Ok(Err(_)) => "refused",
        Err(_) => "timed-out",
    }
}
