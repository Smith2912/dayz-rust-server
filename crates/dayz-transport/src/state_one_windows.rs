//! Actual owned Windows operations for the scoped state1 branch.
//! Validated payload length and key lifetimes are explicit Rust adapter policy.

use crate::{
    peer_keys_windows::{OwnedPeerKey, PeerKeyProvider},
    peer_serialize::PeerSerializeSafetyError,
    rsa_components::RsaComponentsSafetyError,
    rsa_public_windows::{OwnedBoundRsaPublicKey, RsaBindingProvider, RsaDecodeSafetyError},
    state_one::StateOneBackend,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateOneCryptoError {
    Import(RsaComponentsSafetyError),
    Serialize(PeerSerializeSafetyError),
    Encrypt(RsaDecodeSafetyError),
}

/// Caller-selected bounded factories, without inferred native provider identity.
pub struct WindowsStateOneBackend<'a> {
    public: &'a RsaBindingProvider,
    peers: &'a mut PeerKeyProvider,
}

impl<'a> WindowsStateOneBackend<'a> {
    pub fn new(public: &'a RsaBindingProvider, peers: &'a mut PeerKeyProvider) -> Self {
        Self { public, peers }
    }
}

impl StateOneBackend for WindowsStateOneBackend<'_> {
    type Key = OwnedPeerKey;
    type Public = OwnedBoundRsaPublicKey;
    type Error = StateOneCryptoError;

    fn import_public(
        &mut self,
        output: &mut Option<Self::Public>,
        payload: &[u8],
    ) -> Result<u64, Self::Error> {
        self.public
            .import_components(payload, output)
            .map(u64::from)
            .map_err(StateOneCryptoError::Import)
    }

    fn generate(&mut self, output: &mut Option<Self::Key>) -> Result<u32, Self::Error> {
        Ok(self.peers.generate(output))
    }

    fn serialize(
        &mut self,
        key: &Self::Key,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, Self::Error> {
        key.write_material(output, count)
            .map_err(StateOneCryptoError::Serialize)
    }

    fn encrypt(
        &mut self,
        key: &Self::Public,
        output: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, Self::Error> {
        key.encrypt_local(output, count, capacity)
            .map_err(StateOneCryptoError::Encrypt)
    }

    fn release_public(&mut self, key: Self::Public) {
        drop(key);
    }

    fn release_peer(&mut self, key: Self::Key) {
        drop(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        handshake_record::{HandlerOutput, HandshakeRecord, RecordMetadata},
        receive_crypto_windows::HashMode,
        rsa_public_windows::{OwnedRsaKeyPair, RsaBindingContext},
        state_one::process_state_one,
        state_two::process_state_two,
        state_two_windows::WindowsStateTwoBackend,
    };
    use std::rc::Rc;

    fn rsa() -> Rc<OwnedRsaKeyPair> {
        let provider = RsaBindingProvider::new(1).unwrap();
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(provider.bind(&mut binding, 1_u32), 0);
        binding.right().unwrap().clone()
    }

    fn record(state: u32) -> HandshakeRecord<OwnedPeerKey> {
        HandshakeRecord {
            reset_words: [17, 23],
            state,
            key: None,
            metadata: RecordMetadata {
                association: 31,
                route: [0x47; 8],
                auxiliary: [0x69; 8],
            },
        }
    }

    #[test]
    fn real_state_one_and_two_exchange_actual_keys_and_encrypted_replies() {
        let rsa = rsa();
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let public = RsaBindingProvider::new(1).unwrap();
            let mut sender_factory = PeerKeyProvider::new(1, mode).unwrap();
            let mut receiver_factory = PeerKeyProvider::new(1, mode).unwrap();
            let mut sender_backend = WindowsStateOneBackend::new(&public, &mut sender_factory);
            let mut receiver_backend = WindowsStateTwoBackend::new(&rsa, &mut receiver_factory);
            let mut sender = record(1);
            let mut receiver = record(2);
            let mut output = [0xaa; 512];
            let mut count = 512;
            let mut result = None;
            assert_eq!(
                process_state_one(
                    &mut sender_backend,
                    &mut sender,
                    &[],
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(0)
            );
            assert_eq!(count, 2);
            assert_eq!(output[..2], [0, 0]);
            assert_eq!(sender.state, 1);
            assert!(sender.key.is_none());
            assert_eq!(
                result,
                Some(HandlerOutput {
                    kind: 1,
                    metadata: sender.metadata
                })
            );
            let request = output[..2].to_vec();
            count = 512;
            result = None;
            assert_eq!(
                process_state_two(
                    &mut receiver_backend,
                    &mut receiver,
                    &request,
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(0)
            );
            let public_reply = output[..count as usize].to_vec();
            count = 512;
            result = None;
            assert_eq!(
                process_state_one(
                    &mut sender_backend,
                    &mut sender,
                    &public_reply,
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(0)
            );
            assert_eq!(count, 256);
            assert_eq!(sender.state, 3);
            assert!(sender.key.is_some());
            assert_eq!(
                result,
                Some(HandlerOutput {
                    kind: 1,
                    metadata: sender.metadata
                })
            );
            assert_eq!(
                public.live_records(),
                0,
                "temporary public key released on success"
            );
            let material_reply = output[..count as usize].to_vec();
            count = 512;
            result = None;
            assert_eq!(
                process_state_two(
                    &mut receiver_backend,
                    &mut receiver,
                    &material_reply,
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(0)
            );
            assert_eq!(count, 42);
            assert_eq!(receiver.state, 4);
            assert_eq!(
                result,
                Some(HandlerOutput {
                    kind: 3,
                    metadata: receiver.metadata
                })
            );
            assert_eq!(
                sender
                    .key
                    .as_mut()
                    .unwrap()
                    .transform(&mut output, &mut count),
                Ok(0)
            );
            assert_eq!(count, 2);
            assert_eq!(output[..2], [0x30, 0]);
            let mut stripped = 99;
            assert_eq!(
                crate::local_receive::local_receive_postprocess(3, &output, count, &mut stripped),
                Ok(1)
            );
            assert_eq!(stripped, 0);
            let mut sender_material = [0; 72];
            let mut receiver_material = [0; 72];
            let mut sender_count = 72;
            let mut receiver_count = 72;
            assert_eq!(
                sender
                    .key
                    .as_ref()
                    .unwrap()
                    .write_material(&mut sender_material, &mut sender_count),
                Ok(0)
            );
            assert_eq!(
                receiver
                    .key
                    .as_ref()
                    .unwrap()
                    .write_material(&mut receiver_material, &mut receiver_count),
                Ok(0)
            );
            assert!(sender_material == receiver_material);
            assert_eq!(sender_factory.live_records(), 1);
            assert_eq!(receiver_factory.live_records(), 1);
            drop(sender);
            drop(receiver);
            assert_eq!(sender_factory.live_records(), 0);
            assert_eq!(receiver_factory.live_records(), 0);
            // No state3/4 migration, dispatcher, framing or client was run.
        }
    }

    #[test]
    fn actual_generation_and_output_shortages_release_the_right_owned_keys() {
        let rsa = rsa();
        let mut public_reply = [0; 512];
        let mut size = 512;
        assert_eq!(rsa.write_local_reply(&mut public_reply, &mut size), Ok(0));
        let input = &public_reply[..size as usize];
        for capacity in [71, 72, 73, 74] {
            let public = RsaBindingProvider::new(1).unwrap();
            let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
            let mut backend = WindowsStateOneBackend::new(&public, &mut peers);
            let mut record = record(1);
            let mut output = [0xaa; 512];
            let mut count = capacity;
            let old = Some(HandlerOutput {
                kind: 99,
                metadata: record.metadata,
            });
            let mut result = old;
            assert_eq!(
                process_state_one(
                    &mut backend,
                    &mut record,
                    input,
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(3)
            );
            assert_eq!(count, capacity);
            assert_eq!(record.state, 1);
            assert!(record.key.is_none());
            assert_eq!(result, old);
            assert_eq!(public.live_records(), 0);
            assert_eq!(peers.live_records(), 0);
            if capacity == 71 {
                assert_eq!(output, [0xaa; 512], "before-copy shortage");
            } else if capacity < 74 {
                assert!(
                    output[..72].iter().any(|&byte| byte != 0xaa),
                    "serialized bytes precede suffix shortage"
                );
                assert_eq!(output[72..], [0xaa; 440]);
            }
            // At74 the real RSA output is too small. Failed CNG buffer effects
            // are deliberately unasserted; count and ownership remain checked.
        }
        let public = RsaBindingProvider::new(1).unwrap();
        let mut peers = PeerKeyProvider::new(0, HashMode::Ephemeral).unwrap();
        let mut backend = WindowsStateOneBackend::new(&public, &mut peers);
        let mut record = record(1);
        let mut output = [0xaa; 512];
        let mut count = 512;
        let mut result = None;
        assert_eq!(
            process_state_one(
                &mut backend,
                &mut record,
                input,
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(2)
        );
        assert_eq!(
            public.live_records(),
            0,
            "temporary released after failed generation"
        );
        assert_eq!(record.state, 1);
        assert!(record.key.is_none());
        assert_eq!(output, [0xaa; 512]);
        assert_eq!(count, 512);
        assert_eq!(result, None);
    }
}
