//! Run separately from the parallel HTTP fixtures that also allocate ephemeral ports.
use coldsteel::web::WebPanel;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Duration;

#[test]
fn hosted_panel_serves_and_frees_its_port_when_dropped() {
    let panel = WebPanel::spawn(0, None).unwrap();
    let url = panel.url();
    let address: SocketAddr = url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix('/')
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(url, format!("http://127.0.0.1:{}/", address.port()));
    assert!(WebPanel::spawn(address.port(), None).is_err(), "port is taken");

    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(stream, "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n").unwrap();
    // Close the client write side first so the server port need not enter TIME_WAIT.
    stream.shutdown(Shutdown::Write).unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).unwrap();
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    drop(stream);
    drop(panel);

    let restarted = WebPanel::spawn(address.port(), None).unwrap();
    assert_eq!(restarted.url(), url);
    drop(restarted);
    assert!(TcpStream::connect(address).is_err(), "the listener is still running");
}
