//! An Android phone on the same link the iPhone app uses: the sync
//! service, a numeric-comparison bond, the published L2CAP channel, one
//! framed request, and the revision written back. No radio and no APK.
//! The four UUIDs match `apps/companion/modules/android/VanaLink.kt`.

/// Sync service, PSM, revision and ack. The same four the iPhone module
/// advertises for.
pub const SERVICE: &str = "56414e41-0001-4c69-6e6b-c606c606c606";
pub const PSM_CHARACTERISTIC: &str = "56414e41-0002-4c69-6e6b-c606c606c606";
pub const REVISION_CHARACTERISTIC: &str = "56414e41-0003-4c69-6e6b-c606c606c606";
pub const ACK_CHARACTERISTIC: &str = "56414e41-0004-4c69-6e6b-c606c606c606";
/// The channel the firmware publishes when the PSM characteristic is read.
pub const SYNC_PSM: u16 = 0x0081;
/// One L2CAP SDU, length prefix included.
pub const FRAME: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub enum LinkError {
    /// Nothing advertised the sync service.
    NotFound,
    /// A read or a channel the bond has not unlocked.
    BondRequired,
    /// The channel is shut, or the published PSM is not the sync channel.
    ChannelClosed,
    /// A frame arrived short, or the reply never ended.
    Empty,
}

/// The phone's view of one bike computer.
pub struct AndroidPhone {
    bonded: bool,
    channel: bool,
    revision: Option<u32>,
}

impl AndroidPhone {
    pub fn new() -> Self {
        Self {
            bonded: false,
            channel: false,
            revision: None,
        }
    }

    pub fn bonded(&self) -> bool {
        self.bonded
    }

    pub fn channel_open(&self) -> bool {
        self.channel
    }

    /// Scan, confirm the digits, open the published channel, read status,
    /// write the revision back and close the channel. The bond stays.
    pub fn sync_status(&mut self, bike: &mut impl Radio) -> Result<String, LinkError> {
        if !bike.advertises(SERVICE) {
            return Err(LinkError::NotFound);
        }
        let digits = bike.pairing_digits()?;
        bike.confirm(digits)?;
        self.bonded = true;
        let psm = bike.read_u16(PSM_CHARACTERISTIC)?;
        if psm != SYNC_PSM {
            return Err(LinkError::ChannelClosed);
        }
        self.revision = Some(bike.read_u32(REVISION_CHARACTERISTIC)?);
        bike.open(psm)?;
        self.channel = true;
        let status = self.exchange(bike, "GET /api/status HTTP/1.1\r\n\r\n")?;
        let revision = self.revision.expect("read before the exchange");
        bike.write_u32(ACK_CHARACTERISTIC, revision)?;
        self.close(bike);
        Ok(status)
    }

    /// One request over the open channel. The bike answers 503 for anything
    /// but status while a ride is being recorded.
    pub fn exchange(&mut self, bike: &mut impl Radio, request: &str) -> Result<String, LinkError> {
        if !self.channel {
            return Err(LinkError::ChannelClosed);
        }
        let reply = bike.exchange(&frames(request))?;
        unframe(&reply)
    }

    pub fn close(&mut self, bike: &mut impl Radio) {
        bike.close();
        self.channel = false;
    }
}

impl Default for AndroidPhone {
    fn default() -> Self {
        Self::new()
    }
}

/// What the phone asks of the bike computer.
pub trait Radio {
    fn advertises(&self, service: &str) -> bool;
    fn pairing_digits(&self) -> Result<u32, LinkError>;
    fn confirm(&mut self, digits: u32) -> Result<(), LinkError>;
    fn read_u16(&self, characteristic: &str) -> Result<u16, LinkError>;
    fn read_u32(&self, characteristic: &str) -> Result<u32, LinkError>;
    fn write_u32(&mut self, characteristic: &str, value: u32) -> Result<(), LinkError>;
    fn open(&mut self, psm: u16) -> Result<(), LinkError>;
    fn exchange(&mut self, frames: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, LinkError>;
    fn close(&mut self);
}

/// A bike computer that speaks the sync service and nothing else.
pub struct Bike {
    pub service: bool,
    pub digits: u32,
    pub bonded: bool,
    pub psm: u16,
    pub revision: u32,
    pub acked: Option<u32>,
    pub channel: bool,
    /// A ride is being recorded: status is the only request that is answered.
    pub riding: bool,
}

impl Default for Bike {
    fn default() -> Self {
        Self {
            service: true,
            digits: 42_917,
            bonded: false,
            psm: SYNC_PSM,
            revision: 7,
            acked: None,
            channel: false,
            riding: false,
        }
    }
}

impl Radio for Bike {
    fn advertises(&self, service: &str) -> bool {
        self.service && service.eq_ignore_ascii_case(SERVICE)
    }

    fn pairing_digits(&self) -> Result<u32, LinkError> {
        if self.service {
            Ok(self.digits)
        } else {
            Err(LinkError::NotFound)
        }
    }

    fn confirm(&mut self, digits: u32) -> Result<(), LinkError> {
        if digits != self.digits {
            return Err(LinkError::BondRequired);
        }
        self.bonded = true;
        Ok(())
    }

    fn read_u16(&self, characteristic: &str) -> Result<u16, LinkError> {
        self.bonded()?;
        if characteristic.eq_ignore_ascii_case(PSM_CHARACTERISTIC) {
            Ok(self.psm)
        } else {
            Err(LinkError::NotFound)
        }
    }

    fn read_u32(&self, characteristic: &str) -> Result<u32, LinkError> {
        self.bonded()?;
        if characteristic.eq_ignore_ascii_case(REVISION_CHARACTERISTIC) {
            Ok(self.revision)
        } else {
            Err(LinkError::NotFound)
        }
    }

    fn write_u32(&mut self, characteristic: &str, value: u32) -> Result<(), LinkError> {
        self.bonded()?;
        if !characteristic.eq_ignore_ascii_case(ACK_CHARACTERISTIC) {
            return Err(LinkError::NotFound);
        }
        self.acked = Some(value);
        Ok(())
    }

    fn open(&mut self, psm: u16) -> Result<(), LinkError> {
        self.bonded()?;
        if psm != self.psm {
            return Err(LinkError::ChannelClosed);
        }
        self.channel = true;
        Ok(())
    }

    fn exchange(&mut self, request: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, LinkError> {
        if !self.channel {
            return Err(LinkError::ChannelClosed);
        }
        let text = unframe(request)?;
        let path = text.split_whitespace().nth(1).unwrap_or("");
        let answer = if self.riding && path != "/api/status" {
            "HTTP/1.1 503 ride\r\n\r\n"
        } else if path == "/api/status" {
            "HTTP/1.1 200\r\n\r\n{\"ready\":true}"
        } else {
            "HTTP/1.1 404\r\n\r\n"
        };
        Ok(frames(answer))
    }

    fn close(&mut self) {
        self.channel = false;
    }
}

impl Bike {
    fn bonded(&self) -> Result<(), LinkError> {
        if self.bonded {
            Ok(())
        } else {
            Err(LinkError::BondRequired)
        }
    }
}

/// Length-prefixed SDUs, and an empty frame to end the message.
pub fn frames(text: &str) -> Vec<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let n = (bytes.len() - at).min(FRAME - 2);
        let mut piece = vec![(n & 0xff) as u8, (n >> 8) as u8];
        piece.extend_from_slice(&bytes[at..at + n]);
        out.push(piece);
        at += n;
    }
    out.push(vec![0, 0]);
    out
}

pub fn unframe(parts: &[Vec<u8>]) -> Result<String, LinkError> {
    let mut body = Vec::new();
    let mut ended = false;
    for part in parts {
        if part.len() < 2 {
            return Err(LinkError::Empty);
        }
        let n = u16::from_le_bytes([part[0], part[1]]) as usize;
        if n == 0 {
            ended = true;
            break;
        }
        if part.len() != n + 2 {
            return Err(LinkError::Empty);
        }
        body.extend_from_slice(&part[2..]);
    }
    if !ended {
        return Err(LinkError::Empty);
    }
    String::from_utf8(body).map_err(|_| LinkError::Empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_read_needs_the_bond_and_leaves_it() {
        let mut bike = Bike::default();
        assert_eq!(
            bike.read_u16(PSM_CHARACTERISTIC),
            Err(LinkError::BondRequired)
        );
        let mut phone = AndroidPhone::new();
        let status = phone.sync_status(&mut bike).unwrap();
        assert!(status.contains("200"), "{status}");
        assert!(status.contains("\"ready\":true"), "{status}");
        assert_eq!(bike.acked, Some(7));
        assert!(phone.bonded());
        assert!(!phone.channel_open());
        assert!(bike.bonded);
        assert!(!bike.channel);
    }

    #[test]
    fn the_wrong_digits_do_not_bond() {
        let mut bike = Bike::default();
        assert_eq!(bike.confirm(1), Err(LinkError::BondRequired));
        assert!(!bike.bonded);
    }

    #[test]
    fn a_missing_service_is_not_the_bike_computer() {
        let mut bike = Bike {
            service: false,
            ..Bike::default()
        };
        let mut phone = AndroidPhone::new();
        assert_eq!(phone.sync_status(&mut bike), Err(LinkError::NotFound));
    }

    #[test]
    fn a_ride_answers_status_and_refuses_the_rest() {
        let mut bike = Bike {
            riding: true,
            ..Bike::default()
        };
        let mut phone = AndroidPhone::new();
        let status = phone.sync_status(&mut bike).unwrap();
        assert!(status.contains("200"), "{status}");
        bike.channel = true;
        phone.channel = true;
        let refused = phone
            .exchange(&mut bike, "GET /api/activities HTTP/1.1\r\n\r\n")
            .unwrap();
        assert!(refused.contains("503"), "{refused}");
    }

    #[test]
    fn a_closed_channel_refuses_the_exchange() {
        let mut bike = Bike::default();
        let mut phone = AndroidPhone::new();
        assert_eq!(
            phone.exchange(&mut bike, "GET /api/status HTTP/1.1\r\n\r\n"),
            Err(LinkError::ChannelClosed)
        );
    }

    #[test]
    fn a_long_request_crosses_more_than_one_frame() {
        let text = "x".repeat(FRAME);
        let parts = frames(&text);
        assert!(parts.len() > 2, "{:?}", parts.len());
        assert_eq!(unframe(&parts).unwrap(), text);
    }

    #[test]
    fn the_android_module_names_the_same_service() {
        let kotlin = include_str!("../../../apps/companion/modules/android/VanaLink.kt");
        for id in [
            SERVICE,
            PSM_CHARACTERISTIC,
            REVISION_CHARACTERISTIC,
            ACK_CHARACTERISTIC,
        ] {
            assert!(
                kotlin.to_ascii_lowercase().contains(id),
                "{id} missing from the Android module"
            );
        }
        for order in ["look", "rest", "offer", "remove", "open", "close", "ack"] {
            assert!(kotlin.contains(order), "{order}");
        }
    }
}
