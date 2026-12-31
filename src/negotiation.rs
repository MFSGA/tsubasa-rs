//! Offline validation of authenticated version-negotiation metadata (§3.3).
//! No socket, handshake encryption, session establishment or relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Truncated,
    Length,
    MissingVersion,
    DuplicateField,
    VersionRange,
    UnsupportedVersion,
    InvalidPadding,
    Timestamp,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    pub minimum: u8,
    pub maximum: u8,
    pub capabilities: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub version: u8,
    pub capabilities: u64,
}
/// Only negotiated version 2 is supported here. Candidate capabilities
/// must be supported by both peers and the local implementation.
pub fn negotiate(offer: Offer, locally_supported: u64) -> Result<Selection, Error> {
    if offer.minimum > offer.maximum {
        return Err(Error::VersionRange);
    }
    if !(offer.minimum..=offer.maximum).contains(&2) {
        return Err(Error::UnsupportedVersion);
    }
    Ok(Selection {
        version: 2,
        capabilities: offer.capabilities & locally_supported,
    })
}
pub fn validate_timestamp(timestamp: u64, now: u64) -> Result<(), Error> {
    if timestamp.abs_diff(now) > 120 {
        Err(Error::Timestamp)
    } else {
        Ok(())
    }
}
/// Read only the offer metadata from an already authenticated plaintext;
/// unknown fields are skipped with bounds checks.
pub fn parse_offer(mut input: &[u8]) -> Result<Offer, Error> {
    let mut version = None;
    let mut caps = None;
    loop {
        let (&tag, rest) = input.split_first().ok_or(Error::Truncated)?;
        if tag == 0 {
            if rest.iter().any(|&x| x != 0) {
                return Err(Error::InvalidPadding);
            }
            break;
        }
        let (&n, rest) = rest.split_first().ok_or(Error::Truncated)?;
        let (field, tail) = rest.split_at_checked(n as usize).ok_or(Error::Length)?;
        input = tail;
        match tag {
            1 => {
                if version.is_some() {
                    return Err(Error::DuplicateField);
                }
                if field.len() != 2 {
                    return Err(Error::Length);
                }
                if field[0] > field[1] {
                    return Err(Error::VersionRange);
                }
                version = Some((field[0], field[1]));
            }
            2 => {
                if caps.is_some() {
                    return Err(Error::DuplicateField);
                }
                let mut bytes = [0u8; 8];
                let len = field.len().min(bytes.len());
                bytes[..len].copy_from_slice(&field[..len]);
                caps = Some(u64::from_le_bytes(bytes));
            }
            _ => {}
        }
    }
    let (minimum, maximum) = version.ok_or(Error::MissingVersion)?;
    Ok(Offer {
        minimum,
        maximum,
        capabilities: caps.unwrap_or(0),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_offer() {
        let offer =
            parse_offer(&[1, 2, 2, 2, 2, 3, 0x08, 0x80, 0x01, 0xff, 1, 0xa0, 0, 0]).unwrap();
        assert_eq!(offer.capabilities, 0x018008);
        assert_eq!(
            negotiate(offer, 8).unwrap(),
            Selection {
                version: 2,
                capabilities: 8
            }
        );
        assert_eq!(negotiate(offer, 0).unwrap().capabilities, 0);
    }
    #[test]
    fn reject_bad_fields() {
        assert_eq!(parse_offer(&[1, 2, 2]), Err(Error::Length));
        assert_eq!(parse_offer(&[1, 2, 3, 2, 0]), Err(Error::VersionRange));
        assert_eq!(
            parse_offer(&[1, 2, 2, 2, 1, 2, 2, 2, 0]),
            Err(Error::DuplicateField)
        );
        assert_eq!(parse_offer(&[1, 2, 2, 2, 0, 1]), Err(Error::InvalidPadding));
        assert_eq!(parse_offer(&[0]), Err(Error::MissingVersion));
    }
    #[test]
    fn version_and_time_bounds() {
        assert_eq!(
            negotiate(
                Offer {
                    minimum: 1,
                    maximum: 1,
                    capabilities: 0
                },
                0
            ),
            Err(Error::UnsupportedVersion)
        );
        assert_eq!(validate_timestamp(120, 0), Ok(()));
        assert_eq!(validate_timestamp(0, 121), Err(Error::Timestamp));
        assert_eq!(validate_timestamp(u64::MAX, 0), Err(Error::Timestamp));
    }
}
