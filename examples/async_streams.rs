//! Loopback protocol fixture for the Tokio API. Only the fixed, symbolic
//! destination is accepted. No received address is used for dialing.
use std::{env, io, net::SocketAddr, time::Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
};
use tsubasa_wire_research::transport::*;
use zeroize::Zeroizing;

const TARGET: &str = "echo.test:7";
const SIZE: usize = 65536;

async fn serve(addr: SocketAddr, link: Link) -> io::Result<()> {
    let mut server = Listener::bind(
        addr,
        vec![User {
            name: "local".to_owned(),
            key: Zeroizing::new([42; 32]),
        }],
        ServerConfig {
            link,
            ..Default::default()
        },
    )?;
    let mut work = JoinSet::new();
    loop {
        tokio::select! {
            incoming = server.accept() => {
                work.spawn(echo(incoming?));
            }
            Some(res) = work.join_next() => res??,
        }
    }
}
async fn echo(msg: Incoming) -> io::Result<()> {
    assert_eq!(msg.user.as_ref(), "local");
    assert_eq!(msg.target, TARGET);
    match msg.flow {
        Flow::Tcp(mut s) => {
            let mut data = Vec::new();
            (&mut s)
                .take((SIZE + 1) as u64)
                .read_to_end(&mut data)
                .await?;
            assert_eq!(data.len(), SIZE);
            data.iter_mut().for_each(|v| *v = !*v);
            s.write_all(&data).await?;
            s.shutdown().await?;
        }
        Flow::Udp(mut f) => {
            for _ in 0..16 {
                let mut data = f.recv().await?;
                data.iter_mut().for_each(|v| *v = !*v);
                f.send(&data)?;
            }
        }
    }
    Ok(())
}

async fn send(addr: SocketAddr, link: Link) -> io::Result<()> {
    let c = Client::connect(
        addr,
        Zeroizing::new([42; 32]),
        ClientConfig {
            link,
            ..Default::default()
        },
    )
    .await?;
    let mut work = JoinSet::new();
    let start = Instant::now();
    for i in 0..4 {
        let c = c.clone();
        work.spawn(async move {
            if link.datagrams == Datagrams::Disabled {
                let mut s = c.open_tcp(TARGET)?;
                let mut data = (0..SIZE)
                    .map(|n| ((31 * n + 7 * i) % 251) as u8)
                    .collect::<Vec<_>>();
                s.write_all(&data).await?;
                s.shutdown().await?;
                data.iter_mut().for_each(|v| *v = !*v);
                let mut reply = Vec::new();
                s.take((SIZE + 1) as u64).read_to_end(&mut reply).await?;
                assert!(data == reply);
            } else {
                let mut f = c.open_udp(TARGET)?;
                for j in 0..16 {
                    let v = (16 * i + j) as u8;
                    f.send(&[v; 512])?;
                    let reply = f.recv().await?;
                    assert_eq!(reply, [!v; 512]);
                }
            }
            Ok::<_, io::Error>(())
        });
    }
    while let Some(res) = work.join_next().await {
        res??;
    }
    let size = if link.datagrams == Datagrams::Disabled {
        4 * SIZE
    } else {
        4 * 16 * 512
    };
    println!("verified 4 {size} {}", start.elapsed().as_micros());
    Ok(())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args = env::args().collect::<Vec<_>>();
    let addr: SocketAddr = args[2].parse().unwrap();
    assert!(addr.ip().is_loopback());
    let link = Link {
        datagrams: match args.get(3).map(String::as_str) {
            None => Datagrams::Disabled,
            Some("inline") => Datagrams::Inline,
            Some("packet") => Datagrams::Packet,
            _ => panic!("invalid fixture mode"),
        },
        ..Default::default()
    };
    match args[1].as_str() {
        "server" => serve(addr, link).await,
        "client" => send(addr, link).await,
        _ => panic!("expected client or server"),
    }
}
