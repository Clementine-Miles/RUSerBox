use rkyv::{Archive, Deserialize, Serialize, rancor, util::AlignedVec};

use super::{Error, Reading};

const HEADER: usize = 12;
const MAGIC: &[u8; 4] = b"SBMH";
const VERSION: u16 = 1;
const MAX_ARCHIVE: usize = 8 * 1024;

#[derive(Archive, Deserialize, Serialize)]
struct StretchV1 {
    end_ms: i64,
    reading: ReadingV1,
}

#[derive(Archive, Deserialize, Serialize)]
enum ReadingV1 {
    Mount {
        used_bytes: u64,
        total_bytes: u64,
    },
    Interface {
        rx_bytes_per_sec: f64,
        tx_bytes_per_sec: f64,
    },
    Gpu {
        name: String,
        usage_percent: Option<f64>,
        memory_used_mib: Option<u64>,
        memory_total_mib: Option<u64>,
    },
    Temperature {
        celsius: f64,
    },
}

impl From<&Reading> for ReadingV1 {
    fn from(value: &Reading) -> Self {
        match value {
            Reading::Mount {
                used_bytes,
                total_bytes,
            } => Self::Mount {
                used_bytes: *used_bytes,
                total_bytes: *total_bytes,
            },
            Reading::Interface {
                rx_bytes_per_sec,
                tx_bytes_per_sec,
            } => Self::Interface {
                rx_bytes_per_sec: *rx_bytes_per_sec,
                tx_bytes_per_sec: *tx_bytes_per_sec,
            },
            Reading::Gpu {
                name,
                usage_percent,
                memory_used_mib,
                memory_total_mib,
            } => Self::Gpu {
                name: name.clone(),
                usage_percent: *usage_percent,
                memory_used_mib: *memory_used_mib,
                memory_total_mib: *memory_total_mib,
            },
            Reading::Temperature { celsius } => Self::Temperature { celsius: *celsius },
        }
    }
}

impl From<ReadingV1> for Reading {
    fn from(value: ReadingV1) -> Self {
        match value {
            ReadingV1::Mount {
                used_bytes,
                total_bytes,
            } => Self::Mount {
                used_bytes,
                total_bytes,
            },
            ReadingV1::Interface {
                rx_bytes_per_sec,
                tx_bytes_per_sec,
            } => Self::Interface {
                rx_bytes_per_sec,
                tx_bytes_per_sec,
            },
            ReadingV1::Gpu {
                name,
                usage_percent,
                memory_used_mib,
                memory_total_mib,
            } => Self::Gpu {
                name,
                usage_percent,
                memory_used_mib,
                memory_total_mib,
            },
            ReadingV1::Temperature { celsius } => Self::Temperature { celsius },
        }
    }
}

pub(super) fn encode(end_ms: i64, reading: &Reading) -> Result<Vec<u8>, Error> {
    let record = StretchV1 {
        end_ms,
        reading: reading.into(),
    };
    let archive = rkyv::to_bytes::<rancor::Error>(&record).map_err(|_| Error::Archive)?;
    wrap(MAGIC, &archive)
}

pub(super) fn wrap(magic: &[u8; 4], archive: &[u8]) -> Result<Vec<u8>, Error> {
    if archive.len() > MAX_ARCHIVE {
        return Err(Error::Archive);
    }
    let mut envelope = Vec::with_capacity(HEADER + archive.len());
    envelope.extend_from_slice(magic);
    envelope.extend_from_slice(&VERSION.to_le_bytes());
    envelope.extend_from_slice(&[0, 0]);
    envelope.extend_from_slice(&(archive.len() as u32).to_le_bytes());
    envelope.extend_from_slice(archive);
    Ok(envelope)
}

pub(super) fn decode(envelope: &[u8]) -> Result<(i64, Reading), Error> {
    let aligned = unwrap(MAGIC, envelope)?;
    let record =
        rkyv::from_bytes::<StretchV1, rancor::Error>(&aligned).map_err(|_| Error::Archive)?;
    Ok((record.end_ms, record.reading.into()))
}

pub(super) fn unwrap(magic: &[u8; 4], envelope: &[u8]) -> Result<AlignedVec<16>, Error> {
    if envelope.len() < HEADER || &envelope[..4] != magic {
        return Err(Error::Archive);
    }
    if envelope[4..6] != VERSION.to_le_bytes() || envelope[6..8] != [0, 0] {
        return Err(Error::Version);
    }
    let size = u32::from_le_bytes(envelope[8..HEADER].try_into().unwrap()) as usize;
    if size > MAX_ARCHIVE || size != envelope.len() - HEADER {
        return Err(Error::Archive);
    }
    let mut aligned = AlignedVec::<16>::with_capacity(size);
    aligned.extend_from_slice(&envelope[HEADER..]);
    Ok(aligned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_validates_length_version_and_archive() {
        let reading = Reading::Temperature { celsius: 1.0 };
        let data = encode(42, &reading).unwrap();
        assert_eq!(decode(&data).unwrap(), (42, reading));
        assert!(matches!(
            decode(&data[..data.len() - 1]),
            Err(Error::Archive)
        ));
        let mut invalid = data.clone();
        invalid[4] = 2;
        assert!(matches!(decode(&invalid), Err(Error::Version)));
        let mut invalid = data;
        invalid[HEADER..].fill(0xff);
        assert!(matches!(decode(&invalid), Err(Error::Archive)));
    }
}
