//! Single-use, keyless adapter to a local Freenet node. See README for framing.
use anyhow::{Result, bail, ensure};
use freenet_stdlib::{
    client_api::{ContractRequest, ContractResponse, HostResponse, WebApi},
    prelude::*,
};
use std::{
    io::{Read, Write},
    sync::Arc,
    time::Duration,
};

const CODE: &[u8] = include_bytes!("../register.wasm");

fn emit(record: &[u8]) -> Result<()> {
    ensure!(record.len() <= 16384);
    let mut out = std::io::stdout().lock();
    out.write_all(&(record.len() as u16).to_be_bytes())?;
    out.write_all(record)?;
    out.flush()?;
    Ok(())
}

async fn run() -> Result<()> {
    let mut input = Vec::new();
    const HEADER: usize = 4 + 2 + 1952 + 32;
    std::io::stdin()
        .take((HEADER + 16385) as u64)
        .read_to_end(&mut input)?;
    ensure!((HEADER..=HEADER + 16384).contains(&input.len()) && input.starts_with(b"OQR2"));
    let port = u16::from_be_bytes(input[4..6].try_into()?);
    let code = Arc::new(ContractCode::from(CODE.to_vec()));
    let contract: ContractContainer = ContractWasmAPIVersion::V1(WrappedContract::new(
        code,
        Parameters::from(input[6..HEADER].to_vec()),
    ))
    .into();
    let key = contract.key();
    let url = format!("ws://127.0.0.1:{port}/v1/contract/command?encodingProtocol=native");
    let (ws, _) = tokio_tungstenite::connect_async(url).await?;
    let mut api = WebApi::start(ws);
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
                return emit(&[]);
            }
            ContractResponse::SubscribeResponse {
                key: k,
                subscribed: true,
            } if !writing && k == key => {}
            ContractResponse::GetResponse { key: k, state, .. } if !writing && k == key => {
                emit(state.as_ref())?
            }
            ContractResponse::UpdateNotification { key: k, update } if !writing && k == key => {
                match update {
                    UpdateData::State(s) | UpdateData::StateAndDelta { state: s, .. } => {
                        emit(s.as_ref())?
                    }
                    UpdateData::Delta(d) => emit(d.as_ref())?,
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
