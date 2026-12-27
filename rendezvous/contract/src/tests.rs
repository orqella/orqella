use super::*;
use ml_dsa::{Keypair, Signer, SigningKey};

fn record(sequence: u64, size: usize, fill: u8) -> (Vec<u8>, Vec<u8>) {
    let signer = SigningKey::<MlDsa65>::from_seed(&[7; 32].into());
    let mut params = signer.verifying_key().encode().to_vec();
    params.extend([9; 32]);
    let mut bytes = DOMAIN.to_vec();
    bytes.extend(sequence.to_be_bytes());
    bytes.extend([9; 32]);
    bytes.resize(size - SIG, fill);
    let signature = signer.sign(&bytes);
    bytes.extend(signature.encode());
    (params, bytes)
}

#[test]
fn verifies_size_selector_and_signature() {
    for size in [DOMAIN.len() + 8 + 32 + 28 + SIG, 16384] {
        let (params, bytes) = record(1, size, 0);
        validate(&params, &bytes).unwrap();
        for index in [0, 1952] {
            let mut wrong = params.clone();
            wrong[index] ^= 1;
            assert!(validate(&wrong, &bytes).is_err());
        }
        for index in [0, DOMAIN.len(), size - SIG - 1, size - 1] {
            let mut wrong = bytes.clone();
            wrong[index] ^= 1;
            assert!(validate(&params, &wrong).is_err());
        }
    }
    for size in [DOMAIN.len() + 8 + 32 + 27 + SIG, 16385] {
        let (params, bytes) = record(1, size, 0);
        assert!(validate(&params, &bytes).is_err());
    }
}

#[test]
fn authenticated_full_records_and_deltas_choose_the_same_winner() {
    let (params, older) = record(255, 4000, 3);
    let (_, newer) = record(256, 4000, 1);
    let (_, winner) = record(256, 4000, 2);
    for (first, second) in [(&newer, &winner), (&winner, &newer)] {
        let state = Register::update_state(
            params.clone().into(),
            older.clone().into(),
            vec![
                UpdateData::State(first.clone().into()),
                UpdateData::Delta(second.clone().into()),
                UpdateData::State(older.clone().into()),
                UpdateData::Delta(Vec::new().into()),
            ],
        )
        .unwrap()
        .unwrap_valid();
        assert_eq!(state.as_ref(), winner);
        for (previous, expected) in [(&older, winner.as_slice()), (&winner, &[][..])] {
            let summary =
                Register::summarize_state(params.clone().into(), previous.clone().into()).unwrap();
            let delta =
                Register::get_state_delta(params.clone().into(), state.clone(), summary).unwrap();
            assert_eq!(delta.as_ref(), expected);
        }
    }
    let mut tampered = winner;
    tampered[DOMAIN.len()] ^= 1;
    assert!(Register::update_state(
        params.into(),
        older.into(),
        vec![UpdateData::Delta(tampered.into())]
    )
    .is_err());
}
