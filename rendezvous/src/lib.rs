//! Private rendezvous prototype.
use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::{
    aead,
    signature::{self, KeyPair, PqdsaKeyPair},
};
use freenet_stdlib::{
    client_api::{ContractRequest, ContractResponse, HostResponse, WebApi},
    prelude::*,
};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

const DOMAIN: &[u8] = b"orqella/register/1\0";
const SIG: usize = 3309;

pub struct Register {
    contract: ContractContainer,
    signing: PqdsaKeyPair,
    encryption: aead::LessSafeKey,
}
pub async fn api(port: u16) -> Result<WebApi> {
    let url = format!("ws://127.0.0.1:{port}/v1/contract/command?encodingProtocol=native");
    let (ws, _) = tokio_tungstenite::connect_async(url).await?;
    Ok(WebApi::start(ws))
}
async fn response(api: &mut WebApi) -> Result<ContractResponse> {
    let reply = timeout(Duration::from_secs(10), api.recv()).await??;
    let HostResponse::ContractResponse(reply) = reply else {
        bail!("unexpected host reply")
    };
    Ok(reply)
}
impl Register {
    pub fn new() -> Result<Self> {
        let signing = PqdsaKeyPair::generate(&signature::ML_DSA_65_SIGNING)?;
        let params = Parameters::from(signing.public_key().as_ref().to_vec());
        let code = ContractCode::from(std::fs::read("/contract.wasm")?);
        let contract =
            ContractWasmAPIVersion::V1(WrappedContract::new(Arc::new(code), params)).into();
        let encryption = aead::LessSafeKey::new(aead::UnboundKey::new(
            &aead::AES_256_GCM,
            &rand::random::<[u8; 32]>(),
        )?);
        Ok(Self {
            contract,
            signing,
            encryption,
        })
    }
    pub fn seal(&self, seq: u64, data: &[u8]) -> Result<Vec<u8>> {
        let iv = rand::random::<[u8; 12]>();
        let mut bytes = DOMAIN.to_vec();
        bytes.extend(seq.to_be_bytes());
        let mut body = data.to_vec();
        self.encryption.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(iv),
            aead::Aad::from(&bytes),
            &mut body,
        )?;
        bytes.extend(iv);
        bytes.extend(body);
        let mut sig = vec![0; SIG];
        ensure!(self.signing.sign(&bytes, &mut sig)? == SIG);
        bytes.extend(sig);
        ensure!(bytes.len() <= 16384);
        Ok(bytes)
    }
    pub fn open(&self, bytes: &[u8]) -> Result<(u64, Vec<u8>)> {
        let n = DOMAIN.len() + 8;
        ensure!(bytes.starts_with(DOMAIN) && (n + 28 + SIG..=16384).contains(&bytes.len()));
        let (signed, sig) = bytes.split_at(bytes.len() - SIG);
        signature::UnparsedPublicKey::new(
            &signature::ML_DSA_65,
            self.signing.public_key().as_ref(),
        )
        .verify(signed, sig)?;
        let seq = u64::from_be_bytes(bytes[DOMAIN.len()..n].try_into()?);
        let iv = aead::Nonce::try_assume_unique_for_key(&signed[n..n + 12])?;
        let mut body = signed[n + 12..].to_vec();
        let clear = self
            .encryption
            .open_in_place(iv, aead::Aad::from(&signed[..n]), &mut body)?;
        Ok((seq, clear.to_vec()))
    }
    pub async fn publish(&self, api: &mut WebApi, state: Vec<u8>, update: bool) -> Result<()> {
        let key = self.contract.key();
        let op = if update {
            ContractRequest::Update {
                key,
                data: UpdateData::State(state.into()),
            }
        } else {
            ContractRequest::Put {
                contract: self.contract.clone(),
                state: state.into(),
                related_contracts: Default::default(),
                subscribe: false,
                blocking_subscribe: false,
            }
        };
        api.send(op.into()).await?;
        match response(api).await.context("publishing register")? {
            ContractResponse::PutResponse { key: k }
            | ContractResponse::UpdateResponse { key: k, .. }
                if k == key =>
            {
                Ok(())
            }
            _ => bail!("missing write acknowledgement"),
        }
    }
    pub async fn read(&self, api: &mut WebApi, subscribe: bool) -> Result<(u64, Vec<u8>)> {
        let key = self.contract.key();
        api.send(
            ContractRequest::Get {
                key: *key.id(),
                return_contract_code: false,
                subscribe,
                blocking_subscribe: subscribe,
            }
            .into(),
        )
        .await?;
        loop {
            match response(api).await? {
                ContractResponse::SubscribeResponse {
                    key: k,
                    subscribed: true,
                } if k == key => continue,
                ContractResponse::GetResponse { key: k, state, .. } => {
                    ensure!(k == key, "wrong key");
                    return self.open(state.as_ref());
                }
                ContractResponse::NotFound { .. } => bail!("register not found"),
                ContractResponse::SubscribeResponse { subscribed, .. } => {
                    bail!("subscribe: {subscribed}")
                }
                ContractResponse::UpdateNotification { key: k, .. } if k == key => continue,
                _ => bail!("unexpected read reply"),
            }
        }
    }
    pub async fn changed(&self, api: &mut WebApi) -> Result<(u64, Vec<u8>)> {
        loop {
            match response(api).await? {
                ContractResponse::UpdateNotification { key, update }
                    if key == self.contract.key() =>
                {
                    return match update {
                        UpdateData::State(s) | UpdateData::StateAndDelta { state: s, .. } => {
                            self.open(s.as_ref())
                        }
                        UpdateData::Delta(d) => self.open(d.as_ref()),
                        _ => bail!("unexpected update"),
                    };
                }
                ContractResponse::SubscribeResponse {
                    subscribed: true, ..
                } => continue,
                _ => bail!("unexpected notification"),
            }
        }
    }
}
