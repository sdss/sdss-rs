//! Detection of connections that are lost without being closed.

use std::io;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};
use tokio::net::TcpStream;

/// Time without receiving anything before checking the connection.
const IDLE: Duration = Duration::from_secs(10);

/// Time between checks, and number of them that fail before closing the connection.
const INTERVAL: Duration = Duration::from_secs(5);
const RETRIES: u32 = 3;

/// Makes the connection fail if the other host does not respond, for example because it lost
/// power or the network. Otherwise, it could take hours to know it.
pub fn enable(stream: &TcpStream) -> io::Result<()> {
    let socket = SockRef::from(stream);
    socket.set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(IDLE)
            .with_interval(INTERVAL)
            .with_retries(RETRIES),
    )?;
    // The checks are not done while there is data that the other host has not acknowledged.
    #[cfg(target_os = "linux")]
    socket.set_tcp_user_timeout(Some(IDLE + INTERVAL * RETRIES))?;
    Ok(())
}
