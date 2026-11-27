use crate::keycodes::CanonicalKey;
use sha2::{Digest, Sha256};

pub const MAGIC: [u8; 4] = *b"SYNU";
pub const PROTOCOL_VERSION: u8 = 2;
pub const MAX_CLIPBOARD_BYTES: usize = 56 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum PacketPayload {
    Hello {
        screen_name: String,
        hostname: String,
        width: u32,
        height: u32,
    },
    AuthChallenge {
        nonce: [u8; 32],
        password_required: bool,
    },
    AuthResponse {
        digest: [u8; 32],
    },
    HelloAck {
        accepted: bool,
        reason: String,
        session_id: u32,
    },
    Ping {
        timestamp_ms: u64,
    },
    Pong {
        timestamp_ms: u64,
    },
    ScreenEnter {
        norm_x: f32,
        norm_y: f32,
    },
    ScreenLeave,
    MouseMove {
        dx: i32,
        dy: i32,
        norm_x: f32,
        norm_y: f32,
    },
    MouseButton {
        button: u8,
        pressed: bool,
    },
    MouseScroll {
        dx: i32,
        dy: i32,
    },
    KeyEvent {
        key: CanonicalKey,
        pressed: bool,
    },
    ClipboardText {
        text: String,
    },
    Ack {
        acked_seq: u32,
    },
    Disconnect,
    /// Client pushes updated live screen resolution to Host.
    ScreenResolution {
        width: u32,
        height: u32,
    },
    /// Host notifies Client that a file is ready to pull over the TCP File Bridge.
    FileOffer {
        transfer_id: u64,
        filename: String,
        size: u64,
    },
    /// Host notifies Client that a normalized TLV clipboard bundle (text/HTML/RTF/XML/PNG)
    /// is ready to pull asynchronously over the dedicated `THCB` TCP channel.
    ClipboardOffer {
        clip_id: u64,
        total_bytes: u32,
        sha256: [u8; 32],
    },
    /// Host notifies Client that copied file-drop entries (`CF_HDROP` / `text/uri-list`) are
    /// ready to stream via `THFT` and place onto the receiver's OS clipboard.
    ClipboardFilesOffer {
        batch_id: u64,
        files: Vec<(u64, String, u64)>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Packet {
    pub seq: u32,
    pub reliable: bool,
    pub payload: PacketPayload,
}

impl Packet {
    pub fn new(seq: u32, reliable: bool, payload: PacketPayload) -> Self {
        Self {
            seq,
            reliable,
            payload,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&MAGIC);
        buf.push(PROTOCOL_VERSION);
        buf.extend_from_slice(&self.seq.to_le_bytes());
        buf.push(u8::from(self.reliable));

        match &self.payload {
            PacketPayload::Hello {
                screen_name,
                hostname,
                width,
                height,
            } => {
                buf.push(1);
                write_str(&mut buf, screen_name);
                write_str(&mut buf, hostname);
                buf.extend_from_slice(&width.to_le_bytes());
                buf.extend_from_slice(&height.to_le_bytes());
            }
            PacketPayload::AuthChallenge {
                nonce,
                password_required,
            } => {
                buf.push(2);
                buf.extend_from_slice(nonce);
                buf.push(u8::from(*password_required));
            }
            PacketPayload::AuthResponse { digest } => {
                buf.push(3);
                buf.extend_from_slice(digest);
            }
            PacketPayload::HelloAck {
                accepted,
                reason,
                session_id,
            } => {
                buf.push(4);
                buf.push(u8::from(*accepted));
                write_str(&mut buf, reason);
                buf.extend_from_slice(&session_id.to_le_bytes());
            }
            PacketPayload::Ping { timestamp_ms } => {
                buf.push(5);
                buf.extend_from_slice(&timestamp_ms.to_le_bytes());
            }
            PacketPayload::Pong { timestamp_ms } => {
                buf.push(6);
                buf.extend_from_slice(&timestamp_ms.to_le_bytes());
            }
            PacketPayload::ScreenEnter { norm_x, norm_y } => {
                buf.push(7);
                buf.extend_from_slice(&norm_x.to_le_bytes());
                buf.extend_from_slice(&norm_y.to_le_bytes());
            }
            PacketPayload::ScreenLeave => {
                buf.push(8);
            }
            PacketPayload::MouseMove {
                dx,
                dy,
                norm_x,
                norm_y,
            } => {
                buf.push(9);
                buf.extend_from_slice(&dx.to_le_bytes());
                buf.extend_from_slice(&dy.to_le_bytes());
                buf.extend_from_slice(&norm_x.to_le_bytes());
                buf.extend_from_slice(&norm_y.to_le_bytes());
            }
            PacketPayload::MouseButton { button, pressed } => {
                buf.push(10);
                buf.push(*button);
                buf.push(u8::from(*pressed));
            }
            PacketPayload::MouseScroll { dx, dy } => {
                buf.push(11);
                buf.extend_from_slice(&dx.to_le_bytes());
                buf.extend_from_slice(&dy.to_le_bytes());
            }
            PacketPayload::KeyEvent { key, pressed } => {
                buf.push(12);
                buf.extend_from_slice(&key.vk.to_le_bytes());
                buf.extend_from_slice(&key.scancode.to_le_bytes());
                buf.extend_from_slice(&key.evdev.to_le_bytes());
                buf.push(u8::from(key.extended));
                buf.push(u8::from(*pressed));
            }
            PacketPayload::ClipboardText { text } => {
                buf.push(13);
                let truncated = if text.len() > MAX_CLIPBOARD_BYTES {
                    let mut end = MAX_CLIPBOARD_BYTES;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    &text[..end]
                } else {
                    text.as_str()
                };
                write_str(&mut buf, truncated);
            }
            PacketPayload::Ack { acked_seq } => {
                buf.push(14);
                buf.extend_from_slice(&acked_seq.to_le_bytes());
            }
            PacketPayload::Disconnect => {
                buf.push(15);
            }
            PacketPayload::ScreenResolution { width, height } => {
                buf.push(16);
                buf.extend_from_slice(&width.to_le_bytes());
                buf.extend_from_slice(&height.to_le_bytes());
            }
            PacketPayload::FileOffer {
                transfer_id,
                filename,
                size,
            } => {
                buf.push(17);
                buf.extend_from_slice(&transfer_id.to_le_bytes());
                write_str(&mut buf, filename);
                buf.extend_from_slice(&size.to_le_bytes());
            }
            PacketPayload::ClipboardOffer {
                clip_id,
                total_bytes,
                sha256,
            } => {
                buf.push(18);
                buf.extend_from_slice(&clip_id.to_le_bytes());
                buf.extend_from_slice(&total_bytes.to_le_bytes());
                buf.extend_from_slice(sha256);
            }
            PacketPayload::ClipboardFilesOffer { batch_id, files } => {
                buf.push(19);
                buf.extend_from_slice(&batch_id.to_le_bytes());
                let count = files.len().min(u16::MAX as usize) as u16;
                buf.extend_from_slice(&count.to_le_bytes());
                for (tid, fname, size) in files.iter().take(count as usize) {
                    buf.extend_from_slice(&tid.to_le_bytes());
                    write_str(&mut buf, fname);
                    buf.extend_from_slice(&size.to_le_bytes());
                }
            }
        }
        buf
    }

    pub fn decode(data: &[u8]) -> anyhow::Result<Self> {
        if data.len() < 11 {
            anyhow::bail!("packet too short");
        }
        if data[0..4] != MAGIC {
            anyhow::bail!("invalid magic");
        }
        if data[4] != PROTOCOL_VERSION {
            anyhow::bail!("unsupported protocol version {}", data[4]);
        }
        let seq = u32::from_le_bytes(data[5..9].try_into()?);
        let reliable = data[9] != 0;
        let msg_type = data[10];
        let mut cursor = &data[11..];

        let payload = match msg_type {
            1 => {
                let screen_name = read_str(&mut cursor)?;
                let hostname = read_str(&mut cursor)?;
                let width = read_u32(&mut cursor)?;
                let height = read_u32(&mut cursor)?;
                PacketPayload::Hello {
                    screen_name,
                    hostname,
                    width,
                    height,
                }
            }
            2 => {
                let nonce = read_bytes::<32>(&mut cursor)?;
                let password_required = read_u8(&mut cursor)? != 0;
                PacketPayload::AuthChallenge {
                    nonce,
                    password_required,
                }
            }
            3 => {
                let digest = read_bytes::<32>(&mut cursor)?;
                PacketPayload::AuthResponse { digest }
            }
            4 => {
                let accepted = read_u8(&mut cursor)? != 0;
                let reason = read_str(&mut cursor)?;
                let session_id = read_u32(&mut cursor)?;
                PacketPayload::HelloAck {
                    accepted,
                    reason,
                    session_id,
                }
            }
            5 => {
                let timestamp_ms = read_u64(&mut cursor)?;
                PacketPayload::Ping { timestamp_ms }
            }
            6 => {
                let timestamp_ms = read_u64(&mut cursor)?;
                PacketPayload::Pong { timestamp_ms }
            }
            7 => {
                let norm_x = read_f32(&mut cursor)?;
                let norm_y = read_f32(&mut cursor)?;
                PacketPayload::ScreenEnter { norm_x, norm_y }
            }
            8 => PacketPayload::ScreenLeave,
            9 => {
                let dx = read_i32(&mut cursor)?;
                let dy = read_i32(&mut cursor)?;
                let norm_x = read_f32(&mut cursor)?;
                let norm_y = read_f32(&mut cursor)?;
                PacketPayload::MouseMove {
                    dx,
                    dy,
                    norm_x,
                    norm_y,
                }
            }
            10 => {
                let button = read_u8(&mut cursor)?;
                let pressed = read_u8(&mut cursor)? != 0;
                PacketPayload::MouseButton { button, pressed }
            }
            11 => {
                let dx = read_i32(&mut cursor)?;
                let dy = read_i32(&mut cursor)?;
                PacketPayload::MouseScroll { dx, dy }
            }
            12 => {
                let vk = read_u16(&mut cursor)?;
                let scancode = read_u16(&mut cursor)?;
                let evdev = read_u16(&mut cursor)?;
                let extended = read_u8(&mut cursor)? != 0;
                let pressed = read_u8(&mut cursor)? != 0;
                PacketPayload::KeyEvent {
                    key: CanonicalKey {
                        vk,
                        scancode,
                        extended,
                        evdev,
                    },
                    pressed,
                }
            }
            13 => {
                let text = read_str(&mut cursor)?;
                PacketPayload::ClipboardText { text }
            }
            14 => {
                let acked_seq = read_u32(&mut cursor)?;
                PacketPayload::Ack { acked_seq }
            }
            15 => PacketPayload::Disconnect,
            16 => {
                let width = read_u32(&mut cursor)?;
                let height = read_u32(&mut cursor)?;
                PacketPayload::ScreenResolution { width, height }
            }
            17 => {
                let transfer_id = read_u64(&mut cursor)?;
                let filename = read_str(&mut cursor)?;
                let size = read_u64(&mut cursor)?;
                PacketPayload::FileOffer {
                    transfer_id,
                    filename,
                    size,
                }
            }
            18 => {
                let clip_id = read_u64(&mut cursor)?;
                let total_bytes = read_u32(&mut cursor)?;
                let sha256 = read_bytes::<32>(&mut cursor)?;
                PacketPayload::ClipboardOffer {
                    clip_id,
                    total_bytes,
                    sha256,
                }
            }
            19 => {
                let batch_id = read_u64(&mut cursor)?;
                let count = read_u16(&mut cursor)? as usize;
                let mut files = Vec::with_capacity(count.min(64));
                for _ in 0..count {
                    let tid = read_u64(&mut cursor)?;
                    let fname = read_str(&mut cursor)?;
                    let size = read_u64(&mut cursor)?;
                    files.push((tid, fname, size));
                }
                PacketPayload::ClipboardFilesOffer { batch_id, files }
            }
            other => anyhow::bail!("unknown message type {other}"),
        };

        Ok(Self {
            seq,
            reliable,
            payload,
        })
    }
}

pub fn compute_auth_digest(nonce: &[u8; 32], password: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(nonce);
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = (bytes.len().min(u16::MAX as usize)) as u16;
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(&bytes[..len as usize]);
}

fn read_u8(cursor: &mut &[u8]) -> anyhow::Result<u8> {
    if cursor.is_empty() {
        anyhow::bail!("unexpected EOF reading u8");
    }
    let v = cursor[0];
    *cursor = &cursor[1..];
    Ok(v)
}

fn read_u16(cursor: &mut &[u8]) -> anyhow::Result<u16> {
    let b = read_bytes::<2>(cursor)?;
    Ok(u16::from_le_bytes(b))
}

fn read_u32(cursor: &mut &[u8]) -> anyhow::Result<u32> {
    let b = read_bytes::<4>(cursor)?;
    Ok(u32::from_le_bytes(b))
}

fn read_i32(cursor: &mut &[u8]) -> anyhow::Result<i32> {
    let b = read_bytes::<4>(cursor)?;
    Ok(i32::from_le_bytes(b))
}

fn read_u64(cursor: &mut &[u8]) -> anyhow::Result<u64> {
    let b = read_bytes::<8>(cursor)?;
    Ok(u64::from_le_bytes(b))
}

fn read_f32(cursor: &mut &[u8]) -> anyhow::Result<f32> {
    let b = read_bytes::<4>(cursor)?;
    Ok(f32::from_le_bytes(b))
}

fn read_bytes<const N: usize>(cursor: &mut &[u8]) -> anyhow::Result<[u8; N]> {
    if cursor.len() < N {
        anyhow::bail!("unexpected EOF reading {N} bytes");
    }
    let out: [u8; N] = cursor[..N].try_into()?;
    *cursor = &cursor[N..];
    Ok(out)
}

fn read_str(cursor: &mut &[u8]) -> anyhow::Result<String> {
    let len = read_u16(cursor)? as usize;
    if cursor.len() < len {
        anyhow::bail!("unexpected EOF reading string of len {len}");
    }
    let s = std::str::from_utf8(&cursor[..len])?.to_string();
    *cursor = &cursor[len..];
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycodes::from_windows;

    #[test]
    fn roundtrip_mouse_move() {
        let pkt = Packet::new(
            42,
            false,
            PacketPayload::MouseMove {
                dx: -15,
                dy: 27,
                norm_x: 0.45,
                norm_y: 0.8,
            },
        );
        let bytes = pkt.encode();
        let decoded = Packet::decode(&bytes).unwrap();
        assert_eq!(pkt, decoded);
    }

    #[test]
    fn roundtrip_key_event() {
        let pkt = Packet::new(
            7,
            true,
            PacketPayload::KeyEvent {
                key: from_windows(0x26, 0x48, true),
                pressed: true,
            },
        );
        let bytes = pkt.encode();
        let decoded = Packet::decode(&bytes).unwrap();
        assert_eq!(pkt, decoded);
    }

    #[test]
    fn roundtrip_hello() {
        let pkt = Packet::new(
            1,
            true,
            PacketPayload::Hello {
                screen_name: "LinuxBox".into(),
                hostname: "arch-pc".into(),
                width: 2560,
                height: 1440,
            },
        );
        let bytes = pkt.encode();
        let decoded = Packet::decode(&bytes).unwrap();
        assert_eq!(pkt, decoded);
    }

    #[test]
    fn roundtrip_screen_resolution() {
        let pkt = Packet::new(
            99,
            true,
            PacketPayload::ScreenResolution {
                width: 3440,
                height: 1440,
            },
        );
        let bytes = pkt.encode();
        let decoded = Packet::decode(&bytes).unwrap();
        assert_eq!(pkt, decoded);
    }

    #[test]
    fn roundtrip_file_offer() {
        let pkt = Packet::new(
            101,
            true,
            PacketPayload::FileOffer {
                transfer_id: 0xDEAD_BEEF_CAFE_1234,
                filename: "archive.zip".into(),
                size: 123_456_789,
            },
        );
        let bytes = pkt.encode();
        let decoded = Packet::decode(&bytes).unwrap();
        assert_eq!(pkt, decoded);
    }

    #[test]
    fn roundtrip_clipboard_offers() {
        let p1 = Packet::new(
            200,
            true,
            PacketPayload::ClipboardOffer {
                clip_id: 42,
                total_bytes: 8192,
                sha256: [0xAB; 32],
            },
        );
        assert_eq!(Packet::decode(&p1.encode()).unwrap(), p1);

        let p2 = Packet::new(
            201,
            true,
            PacketPayload::ClipboardFilesOffer {
                batch_id: 99,
                files: vec![
                    (1, "report.xlsx".into(), 50_000),
                    (2, "chart.png".into(), 120_000),
                ],
            },
        );
        assert_eq!(Packet::decode(&p2.encode()).unwrap(), p2);
    }
}
