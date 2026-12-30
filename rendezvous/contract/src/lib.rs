//! Parameters: ML-DSA-65 public key and a 32-byte mailbox selector.
use freenet_stdlib::prelude::*;
use ml_dsa::{MlDsa65, Signature, Verifier, VerifyingKey};

struct Register;
const DOMAIN: &[u8] = b"orqella/register/2\0";
const SIG: usize = 3309;

fn clock(bytes: &[u8]) -> Result<&[u8], ContractError> {
    if !bytes.starts_with(DOMAIN)
        || bytes.len() > 16384
        || bytes.len() < DOMAIN.len() + 8 + 32 + 28 + SIG
    {
        return Err(ContractError::InvalidState);
    }
    Ok(&bytes[DOMAIN.len()..DOMAIN.len() + 8])
}

fn validate(params: &[u8], bytes: &[u8]) -> Result<(), ContractError> {
    clock(bytes)?;
    let start = DOMAIN.len() + 8;
    if params.len() != 1952 + 32 || params[1952..] != bytes[start..start + 32] {
        return Err(ContractError::InvalidState);
    }
    let key = VerifyingKey::<MlDsa65>::decode(
        params[..1952]
            .try_into()
            .map_err(|_| ContractError::InvalidState)?,
    );
    let (message, signature) = bytes.split_at(bytes.len() - SIG);
    let sig = Signature::try_from(signature).map_err(|_| ContractError::InvalidState)?;
    key.verify(message, &sig)
        .map_err(|_| ContractError::InvalidState)
}

#[contract]
impl ContractInterface for Register {
    fn validate_state(
        p: Parameters<'static>,
        state: State<'static>,
        _: RelatedContracts<'static>,
    ) -> Result<ValidateResult, ContractError> {
        validate(p.as_ref(), state.as_ref())?;
        Ok(ValidateResult::Valid)
    }

    fn update_state(
        p: Parameters<'static>,
        mut state: State<'static>,
        updates: Vec<UpdateData<'static>>,
    ) -> Result<UpdateModification<'static>, ContractError> {
        for update in updates {
            let next = match update {
                UpdateData::State(s) | UpdateData::StateAndDelta { state: s, .. } => s,
                UpdateData::Delta(d) if d.as_ref().is_empty() => continue,
                UpdateData::Delta(d) => State::from(d.as_ref().to_vec()),
                _ => return Err(ContractError::InvalidUpdate),
            };
            let candidate = clock(next.as_ref())?;
            if state.as_ref().is_empty()
                || (candidate, next.as_ref()) > (clock(state.as_ref())?, state.as_ref())
            {
                validate(p.as_ref(), next.as_ref())?;
                state = next;
            }
        }
        clock(state.as_ref())?;
        Ok(UpdateModification::valid(state))
    }

    fn summarize_state(
        _: Parameters<'static>,
        state: State<'static>,
    ) -> Result<StateSummary<'static>, ContractError> {
        Ok(StateSummary::from(clock(state.as_ref())?.to_vec()))
    }

    fn get_state_delta(
        _: Parameters<'static>,
        state: State<'static>,
        summary: StateSummary<'static>,
    ) -> Result<StateDelta<'static>, ContractError> {
        let send = clock(state.as_ref())? > summary.as_ref();
        Ok(StateDelta::from(if send {
            state.as_ref().to_vec()
        } else {
            vec![]
        }))
    }
}

#[cfg(test)]
mod tests;
