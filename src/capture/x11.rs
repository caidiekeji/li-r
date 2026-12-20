//! Native X11 capture: a small X11 wire-protocol client implemented over `std::net`.
//!
//! No `libX11`, XCB, or third-party crate is linked. Requests used: Setup, InternAtom,
//! QueryExtension, GetGeometry, QueryTree, GetWindowAttributes, TranslateCoordinates,
//! GetImage, QueryPointer, GetProperty, GetAtomName and RandR GetMonitors.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::capture::{
    software_dirty_rects, CaptureBackend, CaptureCapabilities, DisplayInfo, WindowInfo,
};
use crate::config::{CaptureSource, CursorMode};
use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::{FrameFormat, RawFrame, Rect};
use crate::time::{MediaClock, MediaTime};

const OP_GET_WINDOW_ATTRIBUTES: u8 = 3;
const OP_GET_GEOMETRY: u8 = 14;
const OP_QUERY_TREE: u8 = 15;
const OP_INTERN_ATOM: u8 = 16;
const OP_GET_ATOM_NAME: u8 = 17;
const OP_GET_PROPERTY: u8 = 20;
const OP_QUERY_POINTER: u8 = 38;
const OP_TRANSLATE_COORDINATES: u8 = 40;
const OP_GET_IMAGE: u8 = 73;
const OP_QUERY_EXTENSION: u8 = 98;

const WINDOW_MAP_STATE_VIEWABLE: u8 = 2;

struct X11Client {
    stream: Box<dyn ReadWrite>,
    sequence: u16,
    setup: SetupInfo,
    read_timeout: Duration,
}

trait ReadWrite: Read + Write + Send {}
impl<T: Read + Write + Send> ReadWrite for T {}

#[derive(Debug, Clone)]
struct SetupInfo {
    root: u32,
    width: u32,
    height: u32,
    root_depth: u8,
    bpp: u8,
    scanline_pad: u8,
    lsb_byte_order: bool,
}

#[derive(Debug)]
struct Geometry {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    #[allow(dead_code)]
    depth: u8,
    #[allow(dead_code)]
    border_width: u16,
}

#[derive(Debug)]
struct WindowAttributes {
    map_state: u8,
}

#[derive(Debug)]
struct Property {
    format: u8,
    #[allow(dead_code)]
    kind: u32,
    value: Vec<u8>,
}

#[derive(Debug)]
struct RawImage {
    #[allow(dead_code)]
    depth: u8,
    data: Vec<u8>,
    bytes_per_line: usize,
    bpp: u8,
}

fn le16(data: &[u8], off: usize) -> Result<u16> {
    let b = data
        .get(off..off + 2)
        .ok_or_else(|| x_parse_err("truncated u16"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn le32(data: &[u8], off: usize) -> Result<u32> {
    let b = data
        .get(off..off + 4)
        .ok_or_else(|| x_parse_err("truncated u32"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn be16(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn x_parse_err(message: &str) -> RsreError {
    RsreError::capture(
        ErrorCode::CaptureUnavailable,
        format!("X11 protocol parse error: {message}"),
    )
}

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

fn parse_display(display: &str) -> Result<(Option<String>, u16, u8)> {
    let (host_part, rest) = match display.split_once(':') {
        Some((h, r)) => (h, r),
        None => return Err(RsreError::config(format!("invalid X11 DISPLAY: {display}"))),
    };
    let (num_part, screen_part) = match rest.split_once('.') {
        Some((n, s)) => (n, Some(s)),
        None => (rest, None),
    };
    let display_num: u16 = num_part
        .parse()
        .map_err(|_| RsreError::config(format!("invalid X11 display number: {display}")))?;
    let screen: u8 = screen_part.unwrap_or("0").parse().unwrap_or(0);
    let host = if host_part.is_empty() || host_part.eq_ignore_ascii_case("unix") {
        None
    } else if let Some(stripped) = host_part.strip_prefix("unix/") {
        // `unix/:99` path-style display: use the standard abstract path socket for :99.
        let _ = stripped;
        None
    } else {
        Some(host_part.to_owned())
    };
    Ok((host, display_num, screen))
}

/// Parse `~/.Xauthority` for a MIT-MAGIC-COOKIE-1 matching the display.
fn read_xauthority(display_num: u16) -> Option<(String, Vec<u8>)> {
    let path = std::env::var_os("XAUTHORITY")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".Xauthority"))
        })?;
    let data = std::fs::read(path).ok()?;
    let hostname = std::env::var("HOSTNAME").ok().or_else(|| {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .map(|s| s.trim().to_owned())
    });
    let disp = display_num.to_string();
    let mut off = 0usize;
    while off + 2 <= data.len() {
        let family = be16(&data, off)?;
        off += 2;
        let alen = be16(&data, off)? as usize;
        off += 2;
        let addr = data.get(off..off + alen)?;
        off += alen;
        let nlen = be16(&data, off)? as usize;
        off += 2;
        let num = data.get(off..off + nlen)?;
        off += nlen;
        let namelen = be16(&data, off)? as usize;
        off += 2;
        let name = data.get(off..off + namelen)?;
        off += namelen;
        let dlen = be16(&data, off)? as usize;
        off += 2;
        let cookie = data.get(off..off + dlen)?;
        off += dlen;
        if name != b"MIT-MAGIC-COOKIE-1" || num != disp.as_bytes() {
            continue;
        }
        let addr_matches = family == 65535
            || (family == 256
                && (addr.is_empty()
                    || Some(String::from_utf8_lossy(addr).to_string()) == hostname))
            || (family == 0 && addr == hostname.as_deref().unwrap_or("").as_bytes());
        if addr_matches {
            return Some((String::from_utf8_lossy(name).into_owned(), cookie.to_vec()));
        }
    }
    None
}

impl X11Client {
    fn connect(display: &str) -> Result<Self> {
        let (host, display_num, _screen) = parse_display(display)?;
        let stream: Box<dyn ReadWrite> = match host {
            None => {
                let path = format!("/tmp/.X11-unix/X{display_num}");
                let stream = std::os::unix::net::UnixStream::connect(&path).map_err(|e| {
                    RsreError::capture(
                        ErrorCode::CaptureUnavailable,
                        format!("cannot connect to X11 socket {path}: {e}"),
                    )
                })?;
                stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
                Box::new(stream)
            }
            Some(host) => {
                let addr = (host.as_str(), 6000 + display_num)
                    .to_socket_addrs()
                    .map_err(|e| {
                        RsreError::capture(
                            ErrorCode::CaptureUnavailable,
                            format!("resolve X11 host failed: {e}"),
                        )
                    })?
                    .next()
                    .ok_or_else(|| {
                        RsreError::capture(
                            ErrorCode::CaptureUnavailable,
                            "X11 host resolved to no address",
                        )
                    })?;
                let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(750))
                    .map_err(|e| {
                        RsreError::capture(
                            ErrorCode::CaptureUnavailable,
                            format!("cannot connect to X11 TCP endpoint: {e}"),
                        )
                    })?;
                stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
                stream.set_nodelay(true).ok();
                Box::new(stream)
            }
        };

        let auth = read_xauthority(display_num);
        let (auth_name, auth_data) = auth.unwrap_or_else(|| (String::new(), Vec::new()));
        let name_bytes = auth_name.as_bytes();
        let mut request = Vec::with_capacity(12 + pad4(name_bytes.len()) + pad4(auth_data.len()));
        request.push(0x6c); // LSBFirst
        request.push(0);
        request.extend_from_slice(&11u16.to_le_bytes());
        request.extend_from_slice(&0u16.to_le_bytes());
        request.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        request.extend_from_slice(&(auth_data.len() as u16).to_le_bytes());
        request.extend_from_slice(name_bytes);
        request.resize(12 + pad4(name_bytes.len()), 0);
        request.extend_from_slice(&auth_data);
        request.resize(12 + pad4(name_bytes.len()) + pad4(auth_data.len()), 0);
        let mut stream = stream;
        stream.write_all(&request).map_err(|e| {
            RsreError::capture(
                ErrorCode::PermissionDenied,
                format!("X11 setup write failed: {e}"),
            )
        })?;

        let mut header = [0u8; 8];
        stream.read_exact(&mut header).map_err(|e| {
            RsreError::capture(
                ErrorCode::CaptureUnavailable,
                format!("X11 setup reply missing: {e}"),
            )
        })?;
        let status = header[0];
        let extra_words = u16::from_le_bytes([header[6], header[7]]) as usize;
        let mut body = vec![0u8; extra_words * 4];
        if !body.is_empty() {
            stream.read_exact(&mut body).map_err(|e| {
                RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    format!("X11 setup body truncated: {e}"),
                )
            })?;
        }
        if status == 0 {
            let reason_len = body.first().copied().unwrap_or(0) as usize;
            let reason = body
                .get(1..1 + reason_len.min(body.len().saturating_sub(1)))
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_else(|| "authentication rejected".to_owned());
            return Err(RsreError::capture(
                ErrorCode::PermissionDenied,
                format!("X11 server rejected connection: {reason}"),
            ));
        }
        if status == 2 {
            return Err(RsreError::capture(
                ErrorCode::PermissionDenied,
                "X11 server requested additional authentication",
            ));
        }
        if status != 1 {
            return Err(x_parse_err(&format!("unexpected setup status {status}")));
        }
        let setup = Self::parse_setup(&body)?;
        Ok(Self {
            stream,
            sequence: 0,
            setup,
            read_timeout: Duration::from_secs(2),
        })
    }

    fn parse_setup(body: &[u8]) -> Result<SetupInfo> {
        if body.len() < 32 {
            return Err(x_parse_err("setup body shorter than 32 bytes"));
        }
        let vendor_len = le16(body, 16)? as usize;
        let num_screens = body[20] as usize;
        let num_formats = body[21] as usize;
        let lsb_byte_order = body[22] == 0;
        let mut off = 32 + pad4(vendor_len);
        let mut formats: Vec<(u8, u8, u8)> = Vec::with_capacity(num_formats);
        for _ in 0..num_formats {
            if off + 8 > body.len() {
                return Err(x_parse_err("truncated pixmap formats"));
            }
            formats.push((body[off], body[off + 1], body[off + 2]));
            off += 8;
        }
        if num_screens == 0 {
            return Err(x_parse_err("X11 setup has no screens"));
        }
        // Parse the first screen (we capture one X screen at a time; multi-monitor is RandR).
        if off + 40 > body.len() {
            return Err(x_parse_err("truncated screen header"));
        }
        let root = le32(body, off)?;
        let width = le16(body, off + 20)? as u32;
        let height = le16(body, off + 22)? as u32;
        let root_depth = body[off + 38];
        let depths_len = body[off + 39] as usize;
        off += 40;
        for _ in 0..depths_len {
            if off + 8 > body.len() {
                return Err(x_parse_err("truncated depth record"));
            }
            let visual_count = le16(body, off + 2)? as usize;
            off += 8;
            for _ in 0..visual_count {
                if off + 24 > body.len() {
                    return Err(x_parse_err("truncated visual type"));
                }
                off += 24;
            }
        }
        let (_, root_bpp, root_pad) = formats
            .iter()
            .find(|(d, _, _)| *d == root_depth)
            .copied()
            .unwrap_or((root_depth, if root_depth <= 16 { 16 } else { 32 }, 32));
        Ok(SetupInfo {
            root,
            width,
            height,
            root_depth,
            bpp: root_bpp,
            scanline_pad: root_pad,
            lsb_byte_order,
        })
    }

    fn next_seq(&mut self) -> u16 {
        self.sequence = self.sequence.wrapping_add(1);
        self.sequence
    }

    fn send(&mut self, request: &[u8]) -> Result<u16> {
        let seq = self.next_seq();
        self.stream.write_all(request).map_err(|e| {
            RsreError::capture(
                ErrorCode::DeviceLost,
                format!("X11 request write failed: {e}"),
            )
        })?;
        Ok(seq)
    }

    fn read_exact_timeout(&mut self, buf: &mut [u8]) -> Result<()> {
        let timeout = self.read_timeout;
        if timeout.is_zero() {
            return Err(RsreError::capture(
                ErrorCode::Timeout,
                "X11 read deadline exceeded",
            ));
        }
        self.stream.read_exact(buf).map_err(|e| {
            let code = match e.kind() {
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => ErrorCode::Timeout,
                _ => ErrorCode::DeviceLost,
            };
            RsreError::capture(code, format!("X11 response read failed: {e}"))
        })
    }

    /// Read one non-event reply and return its wire bytes.
    ///
    /// X11 replies are 32 bytes of fixed header followed by `length * 4` extra bytes. Some
    /// replies (GetWindowAttributes) use more than 8 bytes of fixed fields within that header.
    fn read_reply(&mut self, expected_seq: u16, _fixed_len: usize) -> Result<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if Instant::now() > deadline {
                return Err(RsreError::capture(
                    ErrorCode::Timeout,
                    "X11 reply deadline exceeded",
                ));
            }
            let mut head = [0u8; 8];
            self.read_exact_timeout(&mut head)?;
            let kind = head[0];
            let mut fixed_rest = [0u8; 24];
            self.read_exact_timeout(&mut fixed_rest)?;
            if kind == 0 {
                let error_code = head[1];
                let _seq = u16::from_le_bytes([head[2], head[3]]);
                let bad_value = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
                let code = match error_code {
                    10 | 11 => ErrorCode::PermissionDenied, // BadAccess / BadAlloc
                    3 => ErrorCode::SourceNotFound,         // BadWindow
                    2 => ErrorCode::InvalidRegion,          // BadValue
                    8 => ErrorCode::InvalidRegion,          // BadMatch
                    _ => ErrorCode::DeviceLost,
                };
                return Err(RsreError::capture(
                    code,
                    format!("X11 error {error_code} (bad_value=0x{bad_value:x})"),
                ));
            }
            if kind != 1 {
                // This client selects no events. If one arrives anyway, its full 32-byte body
                // was consumed above and reading continues for the matching reply.
                continue;
            }
            let seq = u16::from_le_bytes([head[2], head[3]]);
            let extra_words = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
            let payload_len = extra_words
                .checked_mul(4)
                .ok_or_else(|| x_parse_err("reply length overflow"))?;
            let mut reply = Vec::with_capacity(32 + payload_len);
            reply.extend_from_slice(&head);
            reply.extend_from_slice(&fixed_rest);
            if payload_len > 0 {
                let old_len = reply.len();
                reply.resize(old_len + payload_len, 0);
                let mut payload = vec![0u8; payload_len];
                self.read_exact_timeout(&mut payload)?;
                reply[old_len..].copy_from_slice(&payload);
            }
            if seq != expected_seq && expected_seq != 0 {
                // Stale reply from an earlier timed-out request; keep waiting for ours.
                continue;
            }
            return Ok(reply);
        }
    }

    fn intern_atom(&mut self, name: &str) -> Result<u32> {
        let bytes = name.as_bytes();
        let total = 8 + pad4(bytes.len());
        let mut req = vec![0u8; total];
        req[0] = OP_INTERN_ATOM;
        req[1] = 0; // only_if_exists = false (create)
        req[2..4].copy_from_slice(&((total / 4) as u16).to_le_bytes());
        req[4..6].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
        req[8..8 + bytes.len()].copy_from_slice(bytes);
        let seq = self.send(&req)?;
        let reply = self.read_reply(seq, 32)?;
        le32(&reply, 8)
    }

    fn get_atom_name(&mut self, atom: u32) -> Result<String> {
        let mut req = [0u8; 8];
        req[0] = OP_GET_ATOM_NAME;
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4..8].copy_from_slice(&atom.to_le_bytes());
        let seq = self.send(&req)?;
        let reply = self.read_reply(seq, 32)?;
        let len = le16(&reply, 8)? as usize;
        let start = 32;
        let end = (start + len).min(reply.len());
        Ok(String::from_utf8_lossy(&reply[start..end]).into_owned())
    }

    fn query_extension(&mut self, name: &str) -> Result<Option<u8>> {
        let bytes = name.as_bytes();
        let total = 8 + pad4(bytes.len());
        let mut req = vec![0u8; total];
        req[0] = OP_QUERY_EXTENSION;
        req[2..4].copy_from_slice(&((total / 4) as u16).to_le_bytes());
        req[4..6].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
        req[8..8 + bytes.len()].copy_from_slice(bytes);
        let seq = self.send(&req)?;
        let reply = self.read_reply(seq, 32)?;
        if reply[8] == 1 {
            Ok(Some(reply[9]))
        } else {
            Ok(None)
        }
    }

    fn get_geometry(&mut self, drawable: u32) -> Result<Geometry> {
        let mut req = [0u8; 8];
        req[0] = OP_GET_GEOMETRY;
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4..8].copy_from_slice(&drawable.to_le_bytes());
        let seq = self.send(&req)?;
        let r = self.read_reply(seq, 32)?;
        Ok(Geometry {
            depth: r[1],
            x: i16::from_le_bytes([r[12], r[13]]),
            y: i16::from_le_bytes([r[14], r[15]]),
            width: le16(&r, 16)?,
            height: le16(&r, 18)?,
            border_width: le16(&r, 20)?,
        })
    }

    fn query_tree(&mut self, window: u32) -> Result<Vec<u32>> {
        let mut req = [0u8; 8];
        req[0] = OP_QUERY_TREE;
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4..8].copy_from_slice(&window.to_le_bytes());
        let seq = self.send(&req)?;
        let r = self.read_reply(seq, 32)?;
        let n = le16(&r, 16)? as usize;
        let mut children = Vec::with_capacity(n);
        for i in 0..n {
            let off = 32 + i * 4;
            if off + 4 <= r.len() {
                children.push(le32(&r, off)?);
            }
        }
        Ok(children)
    }

    fn get_window_attributes(&mut self, window: u32) -> Result<WindowAttributes> {
        let mut req = [0u8; 8];
        req[0] = OP_GET_WINDOW_ATTRIBUTES;
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4..8].copy_from_slice(&window.to_le_bytes());
        let seq = self.send(&req)?;
        let r = self.read_reply(seq, 48)?;
        Ok(WindowAttributes { map_state: r[26] })
    }

    fn translate_coordinates(
        &mut self,
        src_window: u32,
        dst_window: u32,
        src_x: i16,
        src_y: i16,
    ) -> Result<(i16, i16)> {
        let mut req = [0u8; 16];
        req[0] = OP_TRANSLATE_COORDINATES;
        req[2..4].copy_from_slice(&4u16.to_le_bytes());
        req[4..8].copy_from_slice(&src_window.to_le_bytes());
        req[8..12].copy_from_slice(&dst_window.to_le_bytes());
        req[12..14].copy_from_slice(&src_x.to_le_bytes());
        req[14..16].copy_from_slice(&src_y.to_le_bytes());
        let seq = self.send(&req)?;
        let r = self.read_reply(seq, 32)?;
        Ok((
            i16::from_le_bytes([r[12], r[13]]),
            i16::from_le_bytes([r[14], r[15]]),
        ))
    }

    fn query_pointer(&mut self, root: u32) -> Result<Option<(i16, i16)>> {
        let mut req = [0u8; 8];
        req[0] = OP_QUERY_POINTER;
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4..8].copy_from_slice(&root.to_le_bytes());
        let seq = self.send(&req)?;
        let r = self.read_reply(seq, 32)?;
        let same_screen = r[1] != 0;
        if !same_screen {
            return Ok(None);
        }
        Ok(Some((
            i16::from_le_bytes([r[16], r[17]]),
            i16::from_le_bytes([r[18], r[19]]),
        )))
    }

    fn get_property(
        &mut self,
        window: u32,
        property: u32,
        long_length: u32,
    ) -> Result<Option<Property>> {
        let mut req = [0u8; 24];
        req[0] = OP_GET_PROPERTY;
        req[1] = 0;
        req[2..4].copy_from_slice(&6u16.to_le_bytes());
        req[4..8].copy_from_slice(&window.to_le_bytes());
        req[8..12].copy_from_slice(&property.to_le_bytes());
        req[12..16].copy_from_slice(&0u32.to_le_bytes()); // AnyPropertyType
        req[16..20].copy_from_slice(&0u32.to_le_bytes());
        req[20..24].copy_from_slice(&long_length.to_le_bytes());
        let seq = self.send(&req)?;
        let r = self.read_reply(seq, 32)?;
        let format = r[1];
        let kind = le32(&r, 8)?;
        let value_len = le32(&r, 16)? as usize;
        if kind == 0 || format == 0 {
            return Ok(None);
        }
        let byte_len = match format {
            8 | 16 | 32 => value_len.saturating_mul(format as usize / 8),
            _ => return Ok(None),
        };
        let end = (32 + byte_len).min(r.len());
        Ok(Some(Property {
            format,
            kind,
            value: r[32..end].to_vec(),
        }))
    }

    fn randr_monitors(&mut self) -> Vec<(String, i32, i32, u32, u32, bool)> {
        let Ok(Some(randr_op)) = self.query_extension("RANDR") else {
            return Vec::new();
        };
        // RANDR QueryVersion 1.5 (minor 0).
        let mut req = [0u8; 12];
        req[0] = randr_op;
        req[1] = 0;
        req[2..4].copy_from_slice(&3u16.to_le_bytes());
        req[4..8].copy_from_slice(&1u32.to_le_bytes());
        req[8..12].copy_from_slice(&5u32.to_le_bytes());
        let Ok(seq) = self.send(&req) else {
            return Vec::new();
        };
        let Ok(ver) = self.read_reply(seq, 32) else {
            return Vec::new();
        };
        let major = le32(&ver, 8).unwrap_or(0);
        let minor = le32(&ver, 12).unwrap_or(0);
        if (major, minor) < (1, 5) {
            return Vec::new();
        }
        // GetMonitors 1.5 (minor 42): window=root, get_active=true.
        let mut req = [0u8; 12];
        req[0] = randr_op;
        req[1] = 42;
        req[2..4].copy_from_slice(&3u16.to_le_bytes());
        req[4..8].copy_from_slice(&self.setup.root.to_le_bytes());
        req[8] = 1;
        let Ok(seq) = self.send(&req) else {
            return Vec::new();
        };
        let Ok(r) = self.read_reply(seq, 32) else {
            return Vec::new();
        };
        let nmonitors = le32(&r, 12).unwrap_or(0) as usize;
        let mut out = Vec::new();
        let mut off = 32usize;
        for _ in 0..nmonitors {
            if off + 24 > r.len() {
                break;
            }
            let name_atom = le32(&r, off).unwrap_or(0);
            let primary = r[off + 4] != 0;
            let noutput = le16(&r, off + 6).unwrap_or(0) as usize;
            let x = i16::from_le_bytes([r[off + 8], r[off + 9]]) as i32;
            let y = i16::from_le_bytes([r[off + 10], r[off + 11]]) as i32;
            let width = le16(&r, off + 12).unwrap_or(0) as u32;
            let height = le16(&r, off + 14).unwrap_or(0) as u32;
            let name = self.get_atom_name(name_atom).unwrap_or_default();
            out.push((name, x, y, width, height, primary));
            off += 24 + noutput * 4;
        }
        out.retain(|(_, _, _, w, h, _)| *w > 0 && *h > 0);
        out
    }

    fn get_image(
        &mut self,
        drawable: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
    ) -> Result<RawImage> {
        let mut req = [0u8; 20];
        req[0] = OP_GET_IMAGE;
        req[1] = 2; // ZPixmap
        req[2..4].copy_from_slice(&5u16.to_le_bytes());
        req[4..8].copy_from_slice(&drawable.to_le_bytes());
        req[8..10].copy_from_slice(&x.to_le_bytes());
        req[10..12].copy_from_slice(&y.to_le_bytes());
        req[12..14].copy_from_slice(&width.to_le_bytes());
        req[14..16].copy_from_slice(&height.to_le_bytes());
        req[16..20].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
        let seq = self.send(&req)?;
        let reply = self.read_reply(seq, 32)?;
        let depth = reply[1];
        let _visual = le32(&reply, 8)?;
        let data = reply.get(32..).unwrap_or(&[]).to_vec();
        // Choose bpp/scanline pad from the requested drawable's visual/depth. For the root we
        // know the format; for exotic window visuals we capture root instead, so this is root.
        let (_, bpp, pad) = if depth == self.setup.root_depth {
            (depth, self.setup.bpp, self.setup.scanline_pad)
        } else {
            (depth, if depth > 16 { 32 } else { 16 }, 32)
        };
        let bytes_per_line = pad4(
            ((width as usize * bpp as usize) + pad as usize - 1) / pad as usize * pad as usize / 8,
        );
        Ok(RawImage {
            depth,
            data,
            bytes_per_line,
            bpp,
        })
    }

    fn screen_size(&self) -> (u32, u32) {
        (self.setup.width, self.setup.height)
    }

    fn root(&self) -> u32 {
        self.setup.root
    }
}

fn convert_image_to_bgra(image: &RawImage, width: u32, height: u32, lsb: bool) -> Result<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    let row_bytes = w * 4;
    let need = image.bytes_per_line.saturating_mul(h);
    if image.data.len() < need {
        return Err(x_parse_err("GetImage payload shorter than geometry"));
    }
    match image.bpp {
        32 => {
            for y in 0..h {
                let src_row =
                    &image.data[y * image.bytes_per_line..y * image.bytes_per_line + w * 4];
                let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..w {
                    let s = x * 4;
                    let d = x * 4;
                    if lsb {
                        dst_row[d] = src_row[s];
                        dst_row[d + 1] = src_row[s + 1];
                        dst_row[d + 2] = src_row[s + 2];
                    } else {
                        dst_row[d] = src_row[s + 3];
                        dst_row[d + 1] = src_row[s + 2];
                        dst_row[d + 2] = src_row[s + 1];
                    }
                    dst_row[d + 3] = 255;
                }
            }
        }
        24 => {
            for y in 0..h {
                let src_row =
                    &image.data[y * image.bytes_per_line..y * image.bytes_per_line + w * 3];
                let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..w {
                    let s = x * 3;
                    let d = x * 4;
                    if lsb {
                        dst_row[d] = src_row[s];
                        dst_row[d + 1] = src_row[s + 1];
                        dst_row[d + 2] = src_row[s + 2];
                    } else {
                        dst_row[d] = src_row[s + 2];
                        dst_row[d + 1] = src_row[s + 1];
                        dst_row[d + 2] = src_row[s];
                    }
                    dst_row[d + 3] = 255;
                }
            }
        }
        16 => {
            for y in 0..h {
                let src_row =
                    &image.data[y * image.bytes_per_line..y * image.bytes_per_line + w * 2];
                let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..w {
                    let raw = if lsb {
                        u16::from_le_bytes([src_row[x * 2], src_row[x * 2 + 1]])
                    } else {
                        u16::from_be_bytes([src_row[x * 2], src_row[x * 2 + 1]])
                    };
                    let r5 = ((raw >> 11) & 0x1f) as u8;
                    let g6 = ((raw >> 5) & 0x3f) as u8;
                    let b5 = (raw & 0x1f) as u8;
                    let d = x * 4;
                    dst_row[d] = (b5 << 3) | (b5 >> 2);
                    dst_row[d + 1] = (g6 << 2) | (g6 >> 4);
                    dst_row[d + 2] = (r5 << 3) | (r5 >> 2);
                    dst_row[d + 3] = 255;
                }
            }
        }
        other => {
            return Err(RsreError::capture(
                ErrorCode::BackendUnsupported,
                format!("unsupported X11 root pixmap depth {other} bpp"),
            ));
        }
    }
    Ok(out)
}

/// Software cursor drawn into captured BGRX frames when `CursorMode::Visible` is selected.
const CURSOR_ROWS: [&str; 19] = [
    "#..........",
    "##.........",
    "#W#........",
    "#WW#.......",
    "#WWW#......",
    "#WWWW#.....",
    "#WWWWW#....",
    "#WWWWWW#...",
    "#WWWWWWW#..",
    "#WWWWWWWW#.",
    "#WWWWWWWWW#",
    "#WWWWWW####",
    "#WWW#WWW#..",
    "#WW#.#WW#..",
    "#W#..#WW#..",
    "##....#WW#.",
    "#.....#WW#.",
    ".......##..",
    "...........",
];

fn composite_cursor(frame: &mut [u8], width: u32, height: u32, cx: i32, cy: i32) -> Rect {
    let cw = CURSOR_ROWS[0].len() as i32;
    let ch = CURSOR_ROWS.len() as i32;
    let x0 = cx.max(0);
    let y0 = cy.max(0);
    let x1 = (cx + cw).min(width as i32);
    let y1 = (cy + ch).min(height as i32);
    if x1 <= x0 || y1 <= y0 {
        return Rect::default();
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let ch_byte = CURSOR_ROWS[(y - cy) as usize].as_bytes()[(x - cx) as usize];
            if ch_byte == b'.' {
                continue;
            }
            let p = ((y as usize) * width as usize + x as usize) * 4;
            let v = if ch_byte == b'#' { 0 } else { 255 };
            frame[p] = v;
            frame[p + 1] = v;
            frame[p + 2] = v;
            frame[p + 3] = 255;
        }
    }
    Rect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32)
}

/// Platform capture backend for X11 displays, regions and top-level windows.
pub struct X11Backend {
    client: X11Client,
    source: CaptureSource,
    cursor_mode: CursorMode,
    capabilities: CaptureCapabilities,
    clock: Option<Arc<dyn MediaClock>>,
    started: bool,
    fps: u32,
    epoch_ns: u64,
    next_due_ns: u64,
    fixed_region: Option<Rect>,
    window: Option<u32>,
    prev_frame: Option<Vec<u8>>,
    prev_dims: Option<(u32, u32)>,
    display_scale: f32,
}

impl X11Backend {
    pub fn open(
        display: &str,
        source: CaptureSource,
        cursor_mode: CursorMode,
        fps: u32,
    ) -> Result<Self> {
        let mut client = X11Client::connect(display)?;
        let root = client.root();
        let (sw, sh) = client.screen_size();
        let monitors = client.randr_monitors();
        let displays: Vec<DisplayInfo> = if monitors.is_empty() {
            vec![DisplayInfo {
                id: 0,
                name: "screen0".to_owned(),
                x: 0,
                y: 0,
                width: sw,
                height: sh,
                primary: true,
                scale_factor: 1.0,
                rotation: 0,
            }]
        } else {
            monitors
                .into_iter()
                .enumerate()
                .map(|(i, (name, x, y, w, h, primary))| DisplayInfo {
                    id: i as u32,
                    name: if name.is_empty() {
                        format!("monitor{i}")
                    } else {
                        name
                    },
                    x,
                    y,
                    width: w,
                    height: h,
                    primary,
                    scale_factor: 1.0,
                    rotation: 0,
                })
                .collect()
        };
        let primary = displays
            .iter()
            .find(|d| d.primary)
            .or_else(|| displays.first())
            .cloned()
            .ok_or_else(|| {
                RsreError::capture(ErrorCode::CaptureUnavailable, "X11 has no display")
            })?;
        let mut fixed_region = None;
        let mut window = None;
        let mut selected_display = primary.clone();
        match source {
            CaptureSource::PrimaryDisplay => {
                fixed_region = Some(Rect::new(
                    primary.x,
                    primary.y,
                    primary.width,
                    primary.height,
                ));
            }
            CaptureSource::Display { id } => {
                let d = displays
                    .iter()
                    .find(|d| d.id == id)
                    .cloned()
                    .ok_or_else(|| {
                        RsreError::capture(
                            ErrorCode::SourceNotFound,
                            format!("X11 display {id} not found"),
                        )
                    })?;
                selected_display = d.clone();
                fixed_region = Some(Rect::new(d.x, d.y, d.width, d.height));
            }
            CaptureSource::Region { display, rect } => {
                rect.validate()?;
                let d = match display {
                    Some(id) => displays
                        .iter()
                        .find(|d| d.id == id)
                        .cloned()
                        .ok_or_else(|| {
                            RsreError::capture(
                                ErrorCode::SourceNotFound,
                                format!("X11 display {id} not found"),
                            )
                        })?,
                    None => primary.clone(),
                };
                if rect.x < 0
                    || rect.y < 0
                    || rect.x as i64 + rect.width as i64 > d.width as i64
                    || rect.y as i64 + rect.height as i64 > d.height as i64
                {
                    return Err(RsreError::capture(
                        ErrorCode::InvalidRegion,
                        format!(
                            "region ({},{} {}x{}) is outside display {} ({}x{})",
                            rect.x, rect.y, rect.width, rect.height, d.id, d.width, d.height
                        ),
                    ));
                }
                selected_display = d.clone();
                fixed_region = Some(Rect::new(
                    d.x + rect.x,
                    d.y + rect.y,
                    rect.width,
                    rect.height,
                ));
            }
            CaptureSource::Window { id } => {
                if id == 0 || id > u32::MAX as u64 {
                    return Err(RsreError::capture(
                        ErrorCode::SourceNotFound,
                        "invalid X11 window id",
                    ));
                }
                let wid = id as u32;
                // Probe the window now so bad IDs fail before threads are spawned.
                let attrs = client.get_window_attributes(wid).map_err(|_| {
                    RsreError::capture(
                        ErrorCode::SourceNotFound,
                        format!("X11 window 0x{wid:x} not found"),
                    )
                })?;
                if attrs.map_state == 0 {
                    return Err(RsreError::capture(
                        ErrorCode::SourceNotFound,
                        format!("X11 window 0x{wid:x} is unmapped"),
                    ));
                }
                window = Some(wid);
            }
            CaptureSource::Synthetic { .. } => {
                return Err(RsreError::internal(
                    "synthetic source passed to X11 backend",
                ));
            }
        }
        let _ = (selected_display, root);
        let mut caps = CaptureCapabilities::basic("x11-wire", "linux");
        caps.dirty_rects = true; // software tile diff
        caps.cursor_compositing = true;
        caps.window_capture = true;
        caps.region_capture = true;
        caps.multi_monitor = true;
        caps.max_fps = 120;
        caps.native_formats = vec![FrameFormat::Bgra8];
        let initial_fps = fps.clamp(1, 120);
        Ok(Self {
            client,
            source,
            cursor_mode,
            capabilities: caps,
            clock: None,
            started: false,
            fps: initial_fps,
            epoch_ns: 0,
            next_due_ns: 0,
            fixed_region,
            window,
            prev_frame: None,
            prev_dims: None,
            display_scale: primary.scale_factor,
        })
    }

    fn period_ns(&self) -> u64 {
        1_000_000_000u64 / self.fps.max(1) as u64
    }

    fn target_geometry(&mut self) -> Result<Rect> {
        if let Some(wid) = self.window {
            let attrs = self.client.get_window_attributes(wid)?;
            if attrs.map_state != WINDOW_MAP_STATE_VIEWABLE {
                return Err(RsreError::capture(
                    ErrorCode::DeviceLost,
                    format!("X11 window 0x{wid:x} is no longer viewable"),
                ));
            }
            let geo = self.client.get_geometry(wid)?;
            let (ax, ay) = self
                .client
                .translate_coordinates(wid, self.client.root(), 0, 0)?;
            let width = geo.width as u32;
            let height = geo.height as u32;
            if width == 0 || height == 0 {
                return Err(RsreError::capture(
                    ErrorCode::DeviceLost,
                    format!("X11 window 0x{wid:x} has zero size"),
                ));
            }
            self.fixed_region = Some(Rect::new(ax as i32, ay as i32, width, height));
        }
        let region = self
            .fixed_region
            .or_else(|| match self.source {
                CaptureSource::PrimaryDisplay => Some(Rect::new(
                    0,
                    0,
                    self.client.setup.width,
                    self.client.setup.height,
                )),
                _ => None,
            })
            .ok_or_else(|| {
                RsreError::capture(
                    ErrorCode::SourceNotFound,
                    "capture region was never resolved",
                )
            })?;
        // GetImage coordinates are relative to the root window and must fit 16-bit signed values
        // accepted by the protocol.
        if region.x < i16::MIN as i32
            || region.y < i16::MIN as i32
            || region.width == 0
            || region.height == 0
        {
            return Err(RsreError::capture(
                ErrorCode::InvalidRegion,
                "capture region is outside X11 bounds",
            ));
        }
        // Clip to the X screen so an oversized/partially off-screen window does not error.
        let root_rect = Rect::new(0, 0, self.client.setup.width, self.client.setup.height);
        let clipped = region.intersect(&root_rect);
        if clipped.is_empty() {
            return Err(RsreError::capture(
                ErrorCode::InvalidRegion,
                "capture region lies outside the X11 root window",
            ));
        }
        Ok(clipped)
    }

    fn capture(&mut self) -> Result<RawFrame> {
        let region = self.target_geometry()?;
        let root = self.client.root();
        let image = self.client.get_image(
            root,
            region.x as i16,
            region.y as i16,
            region.width as u16,
            region.height as u16,
        )?;
        let mut bgra = convert_image_to_bgra(
            &image,
            region.width,
            region.height,
            self.client.setup.lsb_byte_order,
        )?;
        if self.cursor_mode == CursorMode::Visible {
            if let Ok(Some((px, py))) = self.client.query_pointer(root) {
                let local_x = px as i32 - region.x - 1;
                let local_y = py as i32 - region.y - 1;
                let _ = composite_cursor(&mut bgra, region.width, region.height, local_x, local_y);
            }
        }
        let stride = (region.width as usize) * 4;
        let previous_matches_dims = self.prev_dims == Some((region.width, region.height));
        // Pixel comparison includes the composited cursor, so cursor motion is reported too.
        let dirty = software_dirty_rects(
            region.width,
            region.height,
            stride,
            if previous_matches_dims {
                self.prev_frame.as_deref()
            } else {
                None
            },
            &bgra,
            64,
        );
        self.prev_dims = Some((region.width, region.height));
        self.prev_frame = Some(bgra.clone());
        let clock = self.clock.as_ref().ok_or_else(|| {
            RsreError::engine(ErrorCode::NotStarted, "X11 backend capture clock missing")
        })?;
        let pts = clock.now_ns();
        Ok(RawFrame {
            pts: MediaTime::from_nanos(pts),
            width: region.width,
            height: region.height,
            stride: stride as i32,
            format: FrameFormat::Bgra8,
            rotation_degrees: 0,
            pixel_density: self.display_scale,
            dirty_rects: dirty,
            color_metadata: crate::frame::ColorMetadata::default(),
            payload: crate::frame::FramePayload::Cpu(bgra),
        })
    }
}

impl CaptureBackend for X11Backend {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn capabilities(&self) -> CaptureCapabilities {
        self.capabilities.clone()
    }

    fn start(&mut self, clock: Arc<dyn MediaClock>) -> Result<()> {
        if self.started {
            return Err(RsreError::engine(
                ErrorCode::AlreadyStarted,
                "X11 capture already started",
            ));
        }
        self.epoch_ns = clock.now_ns();
        self.next_due_ns = self.epoch_ns;
        self.prev_frame = None;
        self.prev_dims = None;
        self.clock = Some(clock);
        self.started = true;
        Ok(())
    }

    fn next_frame(&mut self, wait: Duration) -> Result<Option<RawFrame>> {
        if !self.started {
            return Err(RsreError::engine(
                ErrorCode::NotStarted,
                "X11 capture not started",
            ));
        }
        let now = self.clock.as_ref().map(|c| c.now_ns()).unwrap_or(0);
        if now + 200_000 < self.next_due_ns {
            if !wait.is_zero() {
                let delta = self.next_due_ns - now;
                let sleep_ns = delta.min(wait.as_nanos().min(u64::MAX as u128) as u64);
                std::thread::sleep(Duration::from_nanos(sleep_ns.min(20_000_000)));
            }
            return Ok(None);
        }
        let frame = self.capture()?;
        let now_after = self.clock.as_ref().map(|c| c.now_ns()).unwrap_or(0);
        let period = self.period_ns();
        if now_after.saturating_sub(self.next_due_ns) > period.saturating_mul(2) {
            self.next_due_ns = now_after.saturating_add(period);
        } else {
            self.next_due_ns = self.next_due_ns.saturating_add(period);
        }
        Ok(Some(frame))
    }

    fn stop(&mut self) -> Result<()> {
        self.started = false;
        self.clock = None;
        self.prev_frame = None;
        Ok(())
    }

    fn set_target_fps(&mut self, fps: u32) -> Result<()> {
        if !(1..=120).contains(&fps) {
            return Err(RsreError::config("target fps out of range 1..=120"));
        }
        self.fps = fps;
        if let Some(c) = &self.clock {
            self.next_due_ns = c.now_ns().saturating_add(self.period_ns());
        }
        Ok(())
    }
}

/// Enumerate monitors via the X11 RandR 1.5 protocol; falls back to the root screen.
pub fn list_displays(display: &str) -> Result<Vec<DisplayInfo>> {
    let mut client = X11Client::connect(display)?;
    let (w, h) = client.screen_size();
    let monitors = client.randr_monitors();
    if monitors.is_empty() {
        return Ok(vec![DisplayInfo {
            id: 0,
            name: "screen0".to_owned(),
            x: 0,
            y: 0,
            width: w,
            height: h,
            primary: true,
            scale_factor: 1.0,
            rotation: 0,
        }]);
    }
    Ok(monitors
        .into_iter()
        .enumerate()
        .map(|(i, (name, x, y, mw, mh, primary))| DisplayInfo {
            id: i as u32,
            name: if name.is_empty() {
                format!("monitor{i}")
            } else {
                name
            },
            x,
            y,
            width: mw,
            height: mh,
            primary,
            scale_factor: 1.0,
            rotation: 0,
        })
        .collect())
}

/// Enumerate top-level windows. Uses `_NET_CLIENT_LIST` when a window manager provides it,
/// otherwise mapped children of the root window.
pub fn list_windows(display: &str) -> Result<Vec<WindowInfo>> {
    let mut client = X11Client::connect(display)?;
    let root = client.root();
    let client_list_atom = client.intern_atom("_NET_CLIENT_LIST")?;
    let wm_name_atom = client.intern_atom("_NET_WM_NAME")?;
    let utf8_atom = client.intern_atom("UTF8_STRING")?;
    let legacy_name_atom = client.intern_atom("WM_NAME")?;

    let mut ids: Vec<u32> = Vec::new();
    if let Ok(Some(prop)) = client.get_property(root, client_list_atom, 1024) {
        if prop.format == 32 {
            for chunk in prop.value.chunks_exact(4) {
                ids.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
        }
    }
    if ids.is_empty() {
        if let Ok(children) = client.query_tree(root) {
            for child in children {
                if let Ok(attrs) = client.get_window_attributes(child) {
                    if attrs.map_state == WINDOW_MAP_STATE_VIEWABLE {
                        ids.push(child);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    for id in ids.into_iter().take(256) {
        let Ok(attrs) = client.get_window_attributes(id) else {
            continue;
        };
        if attrs.map_state == 0 {
            continue;
        }
        let Ok(geo) = client.get_geometry(id) else {
            continue;
        };
        if geo.width <= 1 || geo.height <= 1 {
            continue;
        }
        let (x, y) = client
            .translate_coordinates(id, root, 0, 0)
            .unwrap_or((geo.x, geo.y));
        let title = client
            .get_property(id, wm_name_atom, 64)
            .ok()
            .flatten()
            .filter(|p| p.format == 8)
            .map(|p| String::from_utf8_lossy(&p.value).into_owned())
            .or_else(|| {
                client
                    .get_property(id, legacy_name_atom, 64)
                    .ok()
                    .flatten()
                    .filter(|p| p.format == 8)
                    .map(|p| String::from_utf8_lossy(&p.value).into_owned())
            })
            .unwrap_or_default();
        let _ = utf8_atom; // retained for future type filtering
        out.push(WindowInfo {
            id: id as u64,
            title: title.chars().take(256).collect(),
            x: x as i32,
            y: y as i32,
            width: geo.width as u32,
            height: geo.height as u32,
            mapped: attrs.map_state == WINDOW_MAP_STATE_VIEWABLE,
        });
    }
    Ok(out)
}
