// Copyright (c) 2024-present, fjall-rs
// This source code is licensed under both the Apache 2.0 and MIT License
// (found in the LICENSE-* files in the repository)

use crate::lsm_engine::keyspace::config::{DecodeConfig, EncodeConfig};
use byteorder::{ReadBytesExt, WriteBytesExt};

impl EncodeConfig for crate::lsm_engine::config::FilterPolicy {
    fn encode(&self) -> crate::lsm_engine::Slice {
        let mut v = vec![];

        // NOTE: Policies are limited to 255 entries
        #[expect(clippy::cast_possible_truncation)]
        #[expect(clippy::expect_used)]
        v.write_u8(self.len() as u8)
            .expect("cannot fail writing into a vec");

        for item in self.iter() {
            match item {
                crate::lsm_engine::config::FilterPolicyEntry::None => {
                    v.write_u8(0).expect("cannot fail writing into a vec");
                }
                crate::lsm_engine::config::FilterPolicyEntry::Bloom(bloom) => {
                    v.write_u8(1).expect("cannot fail writing into a vec");

                    match bloom {
                        crate::lsm_engine::config::BloomConstructionPolicy::BitsPerKey(bits) => {
                            v.write_u8(0).expect("cannot fail writing into a vec");
                            v.write_f32::<byteorder::LittleEndian>(*bits)
                                .expect("cannot fail writing into a vec");
                        }
                        crate::lsm_engine::config::BloomConstructionPolicy::FalsePositiveRate(
                            fpr,
                        ) => {
                            v.write_u8(1).expect("cannot fail writing into a vec");
                            v.write_f32::<byteorder::LittleEndian>(*fpr)
                                .expect("cannot fail writing into a vec");
                        }
                    }
                }
            }
        }

        v.into()
    }
}

impl DecodeConfig for crate::lsm_engine::config::FilterPolicy {
    fn decode(mut bytes: &[u8]) -> crate::lsm_engine::Result<Self> {
        let len = bytes.read_u8()?;

        let mut v = vec![];

        for _ in 0..len {
            let tag = bytes.read_u8()?;

            match tag {
                0 => {
                    v.push(crate::lsm_engine::config::FilterPolicyEntry::None);
                }
                1 => {
                    let policy_type = bytes.read_u8()?;

                    let policy = match policy_type {
                        0 => {
                            let bits = bytes.read_f32::<byteorder::LittleEndian>()?;

                            crate::lsm_engine::config::FilterPolicyEntry::Bloom(
                                crate::lsm_engine::config::BloomConstructionPolicy::BitsPerKey(
                                    bits,
                                ),
                            )
                        }
                        1 => {
                            let value = bytes.read_f32::<byteorder::LittleEndian>()?;

                            crate::lsm_engine::config::FilterPolicyEntry::Bloom(
                                crate::lsm_engine::config::BloomConstructionPolicy::FalsePositiveRate(value),
                            )
                        }
                        _ => {
                            panic!("unknown bloom filter policy type: {policy_type}");
                        }
                    };

                    v.push(policy);
                }
                _ => {
                    panic!("unknown filter policy tag: {tag}");
                }
            }
        }

        Ok(Self::new(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_filter_policy() -> crate::lsm_engine::Result<()> {
        let policy = crate::lsm_engine::config::FilterPolicy::new([
            crate::lsm_engine::config::FilterPolicyEntry::Bloom(
                crate::lsm_engine::config::BloomConstructionPolicy::BitsPerKey(10.0),
            ),
            crate::lsm_engine::config::FilterPolicyEntry::Bloom(
                crate::lsm_engine::config::BloomConstructionPolicy::FalsePositiveRate(0.01),
            ),
            crate::lsm_engine::config::FilterPolicyEntry::None,
        ]);

        let encoded = policy.encode();
        let decoded = crate::lsm_engine::config::FilterPolicy::decode(&encoded)?;

        assert_eq!(policy, decoded);
        Ok(())
    }
}
