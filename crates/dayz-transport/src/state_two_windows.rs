//! Actual owned crypto backend for the scoped, pseudocode-derived state2 branch.
//! RSA association, peer limits and metadata are explicit Rust caller inputs.

use crate::{
    peer_keys_windows::{OwnedPeerKey, PeerKeyProvider},
    rsa_public::RsaPublicReplyError,
    rsa_public_windows::{OwnedRsaKeyPair, RsaDecodeSafetyError},
    send_transform::SendTransformError,
    state_two::StateTwoBackend,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateTwoCryptoError {
    PublicReply(RsaPublicReplyError),
    Decode(RsaDecodeSafetyError),
    Reply(SendTransformError),
}

/// Borrows actual owners; it does not adopt a native context or infer a peer.
pub struct WindowsStateTwoBackend<'a> {
    rsa: &'a OwnedRsaKeyPair,
    peers: &'a mut PeerKeyProvider,
}

impl<'a> WindowsStateTwoBackend<'a> {
    pub fn new(rsa: &'a OwnedRsaKeyPair, peers: &'a mut PeerKeyProvider) -> Self {
        Self { rsa, peers }
    }
}

impl StateTwoBackend for WindowsStateTwoBackend<'_> {
    type Key = OwnedPeerKey;
    type Error = StateTwoCryptoError;

    fn public_reply(&mut self, output: &mut [u8], count: &mut u64) -> Result<u64, Self::Error> {
        self.rsa
            .write_local_reply(output, count)
            .map_err(StateTwoCryptoError::PublicReply)
    }

    fn decode(
        &mut self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u64, Self::Error> {
        self.rsa
            .decode_local(buffer, count, capacity)
            .map(u64::from)
            .map_err(StateTwoCryptoError::Decode)
    }

    fn import(
        &mut self,
        output: &mut Option<Self::Key>,
        payload: &[u8],
    ) -> Result<u64, Self::Error> {
        Ok(u64::from(self.peers.import(payload, output)))
    }

    fn reply(
        &mut self,
        key: &mut Self::Key,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u64, Self::Error> {
        key.write_handshake_reply(output, count)
            .map_err(StateTwoCryptoError::Reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        peer_keys_windows::fixtures,
        receive_crypto_windows::HashMode,
        rsa_public_windows::{RsaBindingContext, RsaBindingProvider},
        state_two::{HandlerOutput, RecordMetadata, StateTwoRecord, process_state_two},
    };
    use std::rc::Rc;

    fn rsa() -> Rc<OwnedRsaKeyPair> {
        let provider = RsaBindingProvider::new(1).unwrap();
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(provider.bind(&mut binding, 1_u32), 0);
        binding.right().unwrap().clone()
    }

    fn record() -> StateTwoRecord<OwnedPeerKey> {
        StateTwoRecord {
            reset_words: [17, 23],
            state: 2,
            key: None,
            metadata: RecordMetadata {
                association: 19,
                route: [0x34; 8],
                auxiliary: [0x56; 8],
            },
        }
    }

    fn encrypted_material(rsa: &OwnedRsaKeyPair, material: &[u8]) -> ([u8; 512], usize) {
        let mut components = [0; 1024];
        let mut count = 1024;
        assert_eq!(rsa.write_components(&mut components, &mut count), Ok(0));
        let provider = RsaBindingProvider::new(1).unwrap();
        let mut public = None;
        assert_eq!(
            provider.import_components(&components[..count as usize], &mut public),
            Ok(0)
        );
        let mut output = [0; 512];
        let length = material.len();
        output[..length].copy_from_slice(material);
        output[length] = 0x20 | ((length >> 8) as u8 & 15);
        output[length + 1] = length as u8;
        count = (length + 2) as u64;
        assert_eq!(
            public
                .as_ref()
                .unwrap()
                .encrypt_local(&mut output, &mut count, 512),
            Ok(0)
        );
        (output, count as usize)
    }

    #[test]
    fn actual_public_reply_then_material_install_and_encrypted_reply() {
        let rsa = rsa();
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut peers = PeerKeyProvider::new(1, mode).unwrap();
            let mut backend = WindowsStateTwoBackend::new(&rsa, &mut peers);
            let mut record = record();
            let mut output = [0xaa; 512];
            let mut count = 512;
            let mut result = None;
            assert_eq!(
                process_state_two(
                    &mut backend,
                    &mut record,
                    &[0, 0],
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(0)
            );
            assert_eq!(record.state, 2);
            assert!(record.key.is_none());
            assert_eq!(
                result,
                Some(HandlerOutput {
                    kind: 3,
                    metadata: record.metadata
                })
            );
            let mut payload = 0;
            assert_eq!(
                crate::local_receive::local_receive_postprocess(1, &output, count, &mut payload),
                Ok(1)
            );
            let public_provider = RsaBindingProvider::new(1).unwrap();
            let mut imported = None;
            assert_eq!(
                public_provider.import_components(&output[..payload as usize], &mut imported),
                Ok(0)
            );

            let (encrypted, size) = encrypted_material(&rsa, &fixtures::material());
            output.fill(0xaa);
            count = 512;
            result = None;
            assert_eq!(
                process_state_two(
                    &mut backend,
                    &mut record,
                    &encrypted[..size],
                    &mut output,
                    &mut count,
                    &mut result
                ),
                Ok(0)
            );
            assert_eq!(record.state, 4);
            assert!(record.key.is_some());
            assert_eq!(count, 42);
            assert_eq!(
                result,
                Some(HandlerOutput {
                    kind: 3,
                    metadata: record.metadata
                })
            );
            let mut other_provider = PeerKeyProvider::new(1, mode).unwrap();
            let mut other = None;
            assert_eq!(other_provider.import(&fixtures::material(), &mut other), 0);
            assert_eq!(
                other.as_mut().unwrap().transform(&mut output, &mut count),
                Ok(0)
            );
            assert_eq!(count, 2);
            assert_eq!(output[..2], [0x30, 0]);
            // Exact state2 branch is exercised. The state4 receive/association
            // branch and caller-selected connection have not been implemented.
        }
    }

    #[test]
    fn invalid_material_preserves_state_but_post_import_shortage_retains_state_four() {
        let rsa = rsa();
        let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut backend = WindowsStateTwoBackend::new(&rsa, &mut peers);
        let mut record = record();
        let retained = Some(HandlerOutput {
            kind: 99,
            metadata: record.metadata,
        });
        let mut result = retained;
        let mut output = [0xaa; 512];
        let mut count = 512;
        let material = fixtures::material();
        let (bad, size) = encrypted_material(&rsa, &material[..71]);
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &bad[..size],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(4)
        );
        assert_eq!(record.state, 2);
        assert!(record.key.is_none());
        assert_eq!(result, retained);
        assert_eq!(count, 512);
        assert_eq!(output, [0xaa; 512]);

        let (encrypted, size) = encrypted_material(&rsa, &material);
        count = 41;
        assert_eq!(
            process_state_two(
                &mut backend,
                &mut record,
                &encrypted[..size],
                &mut output,
                &mut count,
                &mut result
            ),
            Ok(3)
        );
        assert_eq!(record.state, 4);
        let key = record.key.as_ref().unwrap();
        assert_eq!(result, retained);
        assert_eq!(count, 41);
        assert_eq!(output[..2], [0x30, 0]);
        assert_eq!(output[2..], [0xaa; 510]);
        let mut retained_material = [0; 72];
        let mut retained_count = 72;
        assert_eq!(
            key.write_material(&mut retained_material, &mut retained_count),
            Ok(0)
        );
        assert!(retained_material == material);
        assert_eq!(
            peers.live_records(),
            1,
            "post-import failure retains actual key"
        );
        drop(record);
        assert_eq!(peers.live_records(), 0);
    }
}
