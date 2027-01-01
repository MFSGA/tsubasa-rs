//! Loopback integration fixture. Only the explicitly supplied local target
//! can be reached. One application UDP source per run.
use std::{env, fs, io, net::SocketAddr, time::Duration};
use tokio::{
    io::copy_bidirectional_with_sizes,
    net::{TcpListener, TcpStream, UdpSocket},
};
use tsubasa_wire_research::{
    profiles::{ClientObject, ServerObject},
    transport::{Client, Datagram, Flow, Listener, Stream},
};

fn local(port: u16) -> SocketAddr {
    assert_ne!(port, 0);
    ([127, 0, 0, 1], port).into()
}

async fn tcp(mut socket: TcpStream, mut stream: Stream) -> io::Result<()> {
    socket.set_nodelay(true)?;
    copy_bidirectional_with_sizes(&mut socket, &mut stream, 65536, 65536).await?;
    Ok(())
}

async fn udp(socket: UdpSocket, mut flow: Datagram) -> io::Result<()> {
    const BATCH: usize = 16;
    // Leave room for a full UDP datagram before every receive. Adjacent
    // short packets share one slab and the loop never waits to fill it.
    let mut buf = Vec::with_capacity(65536 + (BATCH - 1) * 2048);
    loop {
        buf.clear();
        tokio::select! {
            n = socket.recv_buf(&mut buf) => {
                let mut ends = [0; BATCH];
                ends[0] = n?;
                let mut count = 1;
                while count < BATCH && buf.capacity() - buf.len() >= 65536 {
                    match socket.try_recv_buf(&mut buf) {
                        Ok(_) => ends[count] = buf.len(),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => return Err(e),
                    }
                    count += 1;
                }
                if count == 1 {
                    flow.send_coalesced_buffer_if_fits(&mut buf, || {}).await?;
                } else {
                    let mut ready: [&[u8]; BATCH] = [&[]; BATCH];
                    let mut start = 0;
                    for i in 0..count {
                        ready[i] = &buf[start..ends[i]];
                        start = ends[i];
                    }
                    flow.send_batch_if_fits(&ready[..count])?;
                }
            }
            bytes = flow.recv() => { socket.send(&bytes?).await?; }
            _ = tokio::time::sleep(Duration::from_secs(60)) => return Ok(()),
        }
    }
}

async fn server(config: &[u8], target: SocketAddr) -> io::Result<()> {
    let ServerObject::Tsubasa(p) = serde_json::from_slice(config)?;
    let addr = SocketAddr::new(p.listen, p.port);
    assert_eq!(addr, local(p.port));
    let options = p.validate()?;
    let mut listener = Listener::bind(addr, p.settings.derive_users().await?, options)?;
    let allowed = target.to_string();
    loop {
        let req = listener.accept().await?;
        if req.target != allowed || !req.source.ip().is_loopback() {
            match req.flow {
                Flow::Tcp(f) => f.reset(),
                Flow::Udp(f) => f.reset(),
            }
            continue;
        }
        tokio::spawn(async move {
            match req.flow {
                Flow::Tcp(stream) => tcp(TcpStream::connect(target).await?, stream).await,
                Flow::Udp(flow) => {
                    let sock = UdpSocket::bind("127.0.0.1:0").await?;
                    sock.connect(target).await?;
                    udp(sock, flow).await
                }
            }
        });
    }
}

async fn client(config: &[u8], target: SocketAddr, app: SocketAddr) -> io::Result<()> {
    let ClientObject::Tsubasa(p) = serde_json::from_slice(config)?;
    assert_eq!(p.server, "127.0.0.1");
    let peer = Client::connect(local(p.port), p.key().await?, p.validate()?).await?;
    let target = target.to_string();
    let sock = UdpSocket::bind(app).await?;
    let listener = TcpListener::bind(app).await?;
    let fwd = async {
        let mut first = [0; 1];
        let (_, src) = sock.peek_from(&mut first).await?;
        sock.connect(src).await?;
        udp(sock, peer.open_udp(&target)?).await
    };
    let accept = async {
        loop {
            let (socket, _) = listener.accept().await?;
            tokio::spawn(tcp(socket, peer.open_tcp(&target)?));
        }
    };
    tokio::select! {
        result = fwd => result,
        result = accept => result,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let mode = args.next().expect("server or client");
    let data = fs::read(args.next().expect("profile"))?;
    let target = local(args.next().expect("target port").parse()?);
    match mode.as_str() {
        "server" => server(&data, target).await?,
        "client" => {
            client(
                &data,
                target,
                local(args.next().expect("application port").parse()?),
            )
            .await?
        }
        _ => panic!("server or client"),
    }
    Ok(())
}
