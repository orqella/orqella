//! Single-use, keyless adapter to a local Freenet node. See README for framing.
use anyhow::{Result, bail, ensure};
use freenet_stdlib::{
    client_api::{
        ClientRequest, ContractRequest, ContractResponse, HostResponse, NodeQuery, QueryResponse,
        WebApi,
    },
    prelude::*,
};
use std::{
    io::{Read, Write},
    sync::Arc,
    time::Duration,
};

const CODE: &[u8] = include_bytes!("../register.wasm");

const HEADER: usize = 4 + 2 + 1952 + 32;

fn emit_record(mut out: impl Write, record: &[u8]) -> Result<()> {
    // Empty frames are reserved for successful writes.
    ensure!((1..=16384).contains(&record.len()));
    out.write_all(&(record.len() as u16).to_be_bytes())?;
    out.write_all(record)?;
    out.flush()?;
    Ok(())
}

fn read_frame(input: impl Read) -> Result<(u16, Vec<u8>)> {
    let mut reader = input.take((HEADER + 16385) as u64);
    let mut input = Vec::new();
    reader.read_to_end(&mut input)?;
    ensure!((HEADER..=HEADER + 16384).contains(&input.len()) && input.starts_with(b"OQR2"));
    let port = u16::from_be_bytes(input[4..6].try_into()?);
    ensure!(port != 0);
    Ok((port, input))
}

async fn connect(port: u16) -> Result<WebApi> {
    let url = format!("ws://127.0.0.1:{port}/v1/contract/command?encodingProtocol=native");
    let (ws, _) = tokio_tungstenite::connect_async(url).await?;
    Ok(WebApi::start(ws))
}

fn readiness_port(args: &[std::ffi::OsString]) -> Result<Option<u16>> {
    let [command, raw] = args else {
        ensure!(args.is_empty());
        return Ok(None);
    };
    ensure!(command == "wait-peer");
    let text = raw
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("invalid port"))?;
    let port = text.parse::<u16>()?;
    ensure!(port != 0 && port.to_string() == text);
    Ok(Some(port))
}

// Read-only preflight for a freshly started network node. A listening
// WebSocket can precede the first peer handshake. Never probe with a PUT.
async fn wait_peer(port: u16) -> Result<()> {
    let mut delay = 100;
    loop {
        let check = async {
            let mut api = connect(port).await?;
            api.send(ClientRequest::NodeQueries(NodeQuery::ConnectedPeers))
                .await?;
            Ok::<_, anyhow::Error>(matches!(
                api.recv().await?,
                HostResponse::QueryResponse(QueryResponse::ConnectedPeers { peers }) if !peers.is_empty()
            ))
        };
        if matches!(
            tokio::time::timeout(Duration::from_secs(2), check).await,
            Ok(Ok(true))
        ) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(delay)).await;
        delay = (delay * 2).min(1000);
    }
}

async fn run() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if let Some(port) = readiness_port(&args)? {
        return tokio::time::timeout(Duration::from_secs(25), wait_peer(port)).await?;
    }
    let (port, input) = read_frame(std::io::stdin())?;
    let code = Arc::new(ContractCode::from(CODE.to_vec()));
    let contract: ContractContainer = ContractWasmAPIVersion::V1(WrappedContract::new(
        code,
        Parameters::from(input[6..HEADER].to_vec()),
    ))
    .into();
    let key = contract.key();
    let mut api = connect(port).await?;
    let writing = input.len() > HEADER;
    let request = if writing {
        ContractRequest::Put {
            contract,
            state: input[HEADER..].to_vec().into(),
            related_contracts: Default::default(),
            subscribe: false,
            blocking_subscribe: false,
        }
    } else {
        ContractRequest::Get {
            key: *key.id(),
            return_contract_code: false,
            subscribe: true,
            blocking_subscribe: true,
        }
    };
    api.send(request.into()).await?;
    loop {
        let HostResponse::ContractResponse(reply) = api.recv().await? else {
            bail!("host")
        };
        match reply {
            // Only an explicit miss for this exact GET is a pending answer.
            // Reserve a length outside the register range; a PUT ack, EOF or
            // transport error must never look like this response.
            ContractResponse::NotFound { instance_id } if !writing && instance_id == *key.id() => {
                let mut out = std::io::stdout().lock();
                out.write_all(&u16::MAX.to_be_bytes())?;
                out.flush()?;
                return Ok(());
            }
            ContractResponse::PutResponse { key: k }
            | ContractResponse::UpdateResponse { key: k, .. }
                if writing && k == key =>
            {
                let mut out = std::io::stdout().lock();
                out.write_all(&0u16.to_be_bytes())?;
                out.flush()?;
                return Ok(());
            }
            ContractResponse::SubscribeResponse {
                key: k,
                subscribed: true,
            } if !writing && k == key => {}
            ContractResponse::GetResponse { key: k, state, .. } if !writing && k == key => {
                emit_record(std::io::stdout().lock(), state.as_ref())?
            }
            ContractResponse::UpdateNotification { key: k, update } if !writing && k == key => {
                match update {
                    UpdateData::State(s) | UpdateData::StateAndDelta { state: s, .. } => {
                        emit_record(std::io::stdout().lock(), s.as_ref())?
                    }
                    UpdateData::Delta(d) if d.as_ref().is_empty() => continue,
                    UpdateData::Delta(d) => emit_record(std::io::stdout().lock(), d.as_ref())?,
                    _ => bail!("delta"),
                }
            }
            _ => bail!("unexpected reply"),
        }
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    // Bound orphan lifetime on abrupt parent shutdown. Never print node data.
    if matches!(
        tokio::time::timeout(Duration::from_secs(95), run()).await,
        Ok(Ok(()))
    ) {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_preflight_accepts_only_an_explicit_loopback_port() -> Result<()> {
        assert_eq!(readiness_port(&[])?, None);
        assert_eq!(
            readiness_port(&["wait-peer".into(), "7509".into()])?,
            Some(7509)
        );
        for raw in ["", "0", "65536", "07509", "+7509", "remote:7509", "7509/"] {
            assert!(readiness_port(&["wait-peer".into(), raw.into()]).is_err());
        }
        assert!(readiness_port(&["wait-peer".into()]).is_err());
        assert!(readiness_port(&["other".into(), "7509".into()]).is_err());
        assert!(readiness_port(&["wait-peer".into(), "7509".into(), "extra".into()]).is_err());
        Ok(())
    }

    #[test]
    fn exact_request_header_and_bounded_record() {
        let mut input = vec![0; HEADER + 16385];
        input[..4].copy_from_slice(b"OQR2");
        assert!(read_frame(&input[..HEADER]).is_err());
        input[4..6].copy_from_slice(&7509u16.to_be_bytes());
        assert!(read_frame(&input[..HEADER - 1]).is_err());
        assert!(read_frame(input.as_slice()).is_err());
        for size in [HEADER, HEADER + 16384] {
            let (port, data) = read_frame(&input[..size]).unwrap();
            assert_eq!(port, 7509);
            assert_eq!(data, input[..size]);
        }
        input[3] = b'1';
        assert!(read_frame(&input[..HEADER]).is_err());
    }

    #[test]
    fn data_frames_never_emit_an_ack_or_missing_sentinel() {
        let mut out = Vec::new();
        assert!(emit_record(&mut out, &[]).is_err());
        assert!(emit_record(&mut out, &[7; 16385]).is_err());
        assert!(out.is_empty());
        emit_record(&mut out, &[7; 16384]).unwrap();
        assert_eq!(out[..2], 16384u16.to_be_bytes());
        assert_eq!(out[2..], [7; 16384]);
    }
}
