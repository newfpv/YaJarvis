//! Native Hysteria 2 client over QUIC (RFC 9000/9114/9204/9221) with optional Salamander obfs.
//!
//! Uses already-locked `quinn` + `rustls` crates, pure-Rust RFC 7693 BLAKE2b-256,
//! and minimal HTTP/3 `/auth` framing so no extra external dependencies are required.
use crate::{
    config::{Config, Upstream},
    protocol::{Address, BoxIo, Target},
    transport::sanitize_err,
};
use bytes::Bytes;
use quinn::{
    AsyncUdpSocket, ClientConfig, Connection, Endpoint, EndpointConfig, RecvStream, SendStream,
    TransportConfig, UdpPoller,
    crypto::rustls::QuicClientConfig,
    udp::{RecvMeta, Transmit},
};
use rustls::{
    ClientConfig as RustlsClientConfig, RootCertStore,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use std::{
    collections::HashMap,
    fmt,
    io::{self, IoSliceMut},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpStream, UdpSocket},
    sync::{Semaphore, mpsc},
};
use x509_parser::prelude::{FromDer, X509Certificate};

const MAX_H3_HEADER_BYTES: usize = 16 * 1024;
const MAX_UDP_PACKET: usize = 8_190;
const MAX_UDP_FRAG_PACKETS: usize = 16;
const UDP_IDLE: Duration = Duration::from_secs(60);
const TCP_REQUEST_ID: u64 = 0x401;

static ROOTS: LazyLock<Arc<RootCertStore>> = LazyLock::new(|| {
    Arc::new(RootCertStore::from_iter(
        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
    ))
});

// ---------------------------------------------------------------------------
// Pure-Rust RFC 7693 BLAKE2b-256 (for Salamander UDP obfuscation)
// ---------------------------------------------------------------------------

const BLAKE2B_IV: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

const BLAKE2B_SIGMA: [[usize; 16]; 12] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
];

fn blake2b_compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
    let mut m = [0u64; 16];
    for (dst, chunk) in m.iter_mut().zip(block.chunks_exact(8)) {
        *dst = u64::from_le_bytes(chunk.try_into().unwrap());
    }
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&BLAKE2B_IV);
    v[12] ^= t as u64;
    v[13] ^= (t >> 64) as u64;
    if last {
        v[14] = !v[14];
    }
    #[inline(always)]
    fn g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
        v[d] = (v[d] ^ v[a]).rotate_right(32);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(24);
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
        v[d] = (v[d] ^ v[a]).rotate_right(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(63);
    }
    for s in &BLAKE2B_SIGMA {
        g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
        g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
        g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
        g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
        g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
        g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
        g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }
    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
}

pub(crate) fn blake2b_256(data: &[u8]) -> [u8; 32] {
    let mut h = BLAKE2B_IV;
    h[0] ^= 0x0101_0020; // fanout=1, depth=1, key_len=0, digest_len=32
    let mut offset = 0usize;
    let mut total = 0u128;
    while data.len().saturating_sub(offset) > 128 {
        let block: &[u8; 128] = data[offset..offset + 128].try_into().unwrap();
        offset += 128;
        total += 128;
        blake2b_compress(&mut h, block, total, false);
    }
    let mut tail = [0u8; 128];
    let rem = &data[offset..];
    tail[..rem.len()].copy_from_slice(rem);
    total += rem.len() as u128;
    blake2b_compress(&mut h, &tail, total, true);
    let mut out = [0u8; 32];
    for (i, word) in h[..4].iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn salamander_key(psk: &[u8], salt: &[u8; 8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(psk.len() + 8);
    buf.extend_from_slice(psk);
    buf.extend_from_slice(salt);
    blake2b_256(&buf)
}

fn salamander_obfuscate(psk: &[u8], salt: [u8; 8], payload: &[u8]) -> Vec<u8> {
    let key = salamander_key(psk, &salt);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&salt);
    for (i, b) in payload.iter().enumerate() {
        out.push(b ^ key[i & 31]);
    }
    out
}

fn salamander_deobfuscate(psk: &[u8], packet: &[u8], out: &mut [u8]) -> Option<usize> {
    if packet.len() <= 8 {
        return None;
    }
    let salt: [u8; 8] = packet[..8].try_into().unwrap();
    let payload = &packet[8..];
    if payload.len() > out.len() {
        return None;
    }
    let key = salamander_key(psk, &salt);
    for (i, b) in payload.iter().enumerate() {
        out[i] = b ^ key[i & 31];
    }
    Some(payload.len())
}

// ---------------------------------------------------------------------------
// Salamander AsyncUdpSocket wrapper for Quinn
// ---------------------------------------------------------------------------

struct SalamanderSocket {
    io: UdpSocket,
    psk: Vec<u8>,
}

impl fmt::Debug for SalamanderSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SalamanderSocket")
    }
}

struct SalamanderPoller {
    socket: Arc<SalamanderSocket>,
}

impl fmt::Debug for SalamanderPoller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SalamanderPoller")
    }
}

impl UdpPoller for SalamanderPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.socket.io.poll_send_ready(cx)
    }
}

impl AsyncUdpSocket for SalamanderSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(SalamanderPoller { socket: self })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let seg = transmit.segment_size.unwrap_or(transmit.contents.len().max(1));
        for chunk in transmit.contents.chunks(seg) {
            let mut salt = [0u8; 8];
            getrandom::fill(&mut salt).map_err(|_| io::Error::other("RNG failed"))?;
            let wrapped = salamander_obfuscate(&self.psk, salt, chunk);
            match self.io.try_send_to(&wrapped, transmit.destination) {
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let limit = bufs.len().min(meta.len());
        if limit == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut scratch = [0u8; 2048];
        let mut count = 0usize;
        while count < limit {
            let mut read_buf = ReadBuf::new(&mut scratch);
            match self.io.poll_recv_from(cx, &mut read_buf) {
                Poll::Ready(Ok(addr)) => {
                    let raw = read_buf.filled();
                    if let Some(n) = salamander_deobfuscate(&self.psk, raw, &mut bufs[count]) {
                        meta[count] = RecvMeta {
                            addr,
                            len: n,
                            stride: n,
                            ecn: None,
                            dst_ip: None,
                        };
                        count += 1;
                    }
                }
                Poll::Ready(Err(e)) => {
                    return if count > 0 {
                        Poll::Ready(Ok(count))
                    } else {
                        Poll::Ready(Err(e))
                    };
                }
                Poll::Pending => {
                    return if count > 0 {
                        Poll::Ready(Ok(count))
                    } else {
                        Poll::Pending
                    };
                }
            }
        }
        Poll::Ready(Ok(count))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// QUIC varint & Hysteria2 framing helpers
// ---------------------------------------------------------------------------

pub(crate) fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
    if v < (1 << 6) {
        out.push(v as u8);
    } else if v < (1 << 14) {
        v |= 0x4000;
        out.extend_from_slice(&(v as u16).to_be_bytes());
    } else if v < (1 << 30) {
        v |= 0x8000_0000;
        out.extend_from_slice(&(v as u32).to_be_bytes());
    } else {
        v |= 0xc000_0000_0000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    }
}

pub(crate) fn decode_varint_slice(buf: &[u8]) -> Option<(u64, usize)> {
    let first = *buf.first()?;
    let len = 1usize << (first >> 6);
    if buf.len() < len {
        return None;
    }
    let mut val = (first & 0x3f) as u64;
    for &b in &buf[1..len] {
        val = (val << 8) | b as u64;
    }
    Some((val, len))
}

async fn read_varint(recv: &mut RecvStream) -> io::Result<u64> {
    let mut first = [0u8; 1];
    recv.read_exact(&mut first)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated QUIC varint"))?;
    let len = 1usize << (first[0] >> 6);
    let mut val = (first[0] & 0x3f) as u64;
    if len > 1 {
        let mut rest = [0u8; 7];
        recv.read_exact(&mut rest[..len - 1])
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated QUIC varint"))?;
        for &b in &rest[..len - 1] {
            val = (val << 8) | b as u64;
        }
    }
    Ok(val)
}

fn format_target_addr(target: &Target) -> io::Result<String> {
    match &target.address {
        Address::Ip(IpAddr::V4(ip)) => Ok(format!("{ip}:{}", target.port)),
        Address::Ip(IpAddr::V6(ip)) => Ok(format!("[{ip}]:{}", target.port)),
        Address::Domain(d) => {
            let s = std::str::from_utf8(d)
                .map_err(|_| io::Error::other("invalid target domain"))?;
            Ok(format!("{s}:{}", target.port))
        }
    }
}

fn parse_target_addr(raw: &str) -> Option<Target> {
    let (host, port_str) = if let Some(rest) = raw.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        (ip, after.strip_prefix(':')?)
    } else {
        raw.rsplit_once(':')?
    };
    let port: u16 = port_str.parse().ok().filter(|p| *p > 0)?;
    let address = if let Ok(ip) = host.parse::<IpAddr>() {
        Address::Ip(ip)
    } else if !host.is_empty()
        && host.len() <= 255
        && host.bytes().all(|c| c > 32 && c < 127)
    {
        Address::Domain(host.as_bytes().to_vec())
    } else {
        return None;
    };
    Some(Target { address, port })
}

fn random_ascii_padding(min: usize, max: usize) -> io::Result<Vec<u8>> {
    let mut rnd = [0u8; 4];
    getrandom::fill(&mut rnd).map_err(|_| io::Error::other("RNG failed"))?;
    let span = max.saturating_sub(min).saturating_add(1);
    let len = min + (u32::from_be_bytes(rnd) as usize % span);
    let mut out = vec![0u8; len];
    getrandom::fill(&mut out).map_err(|_| io::Error::other("RNG failed"))?;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for b in &mut out {
        *b = ALPHABET[(*b as usize) % ALPHABET.len()];
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Minimal RFC 9114 / RFC 9204 QPACK + RFC 7541 Huffman decoder
// ---------------------------------------------------------------------------

// RFC 7541 Appendix B Huffman codes (same table as h2 / nghttp2, MIT).
const HUFFMAN_CODES: [u32; 256] = [
    0x1ff8, 0x7fffd8, 0xfffffe2, 0xfffffe3, 0xfffffe4, 0xfffffe5, 0xfffffe6, 0xfffffe7, 0xfffffe8,
    0xffffea, 0x3ffffffc, 0xfffffe9, 0xfffffea, 0x3ffffffd, 0xfffffeb, 0xfffffec, 0xfffffed,
    0xfffffee, 0xfffffef, 0xffffff0, 0xffffff1, 0xffffff2, 0x3ffffffe, 0xffffff3, 0xffffff4,
    0xffffff5, 0xffffff6, 0xffffff7, 0xffffff8, 0xffffff9, 0xffffffa, 0xffffffb, 0x14, 0x3f8,
    0x3f9, 0xffa, 0x1ff9, 0x15, 0xf8, 0x7fa, 0x3fa, 0x3fb, 0xf9, 0x7fb, 0xfa, 0x16, 0x17, 0x18,
    0x0, 0x1, 0x2, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x5c, 0xfb, 0x7ffc, 0x20, 0xffb,
    0x3fc, 0x1ffa, 0x21, 0x5d, 0x5e, 0x5f, 0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f, 0x70, 0x71, 0x72, 0xfc, 0x73, 0xfd, 0x1ffb, 0x7fff0,
    0x1ffc, 0x3ffc, 0x22, 0x7ffd, 0x3, 0x23, 0x4, 0x24, 0x5, 0x25, 0x26, 0x27, 0x6, 0x74, 0x75,
    0x28, 0x29, 0x2a, 0x7, 0x2b, 0x76, 0x2c, 0x8, 0x9, 0x2d, 0x77, 0x78, 0x79, 0x7a, 0x7b, 0x7ffe,
    0x7fc, 0x3ffd, 0x1ffd, 0xffffffc, 0xfffe6, 0x3fffd2, 0xfffe7, 0xfffe8, 0x3fffd3, 0x3fffd4,
    0x3fffd5, 0x7fffd9, 0x3fffd6, 0x7fffda, 0x7fffdb, 0x7fffdc, 0x7fffdd, 0x7fffde, 0xffffeb,
    0x7fffdf, 0xffffec, 0xffffed, 0x3fffd7, 0x7fffe0, 0xffffee, 0x7fffe1, 0x7fffe2, 0x7fffe3,
    0x7fffe4, 0x1fffdc, 0x3fffd8, 0x7fffe5, 0x3fffd9, 0x7fffe6, 0x7fffe7, 0xffffef, 0x3fffda,
    0x1fffdd, 0xfffe9, 0x3fffdb, 0x3fffdc, 0x7fffe8, 0x7fffe9, 0x1fffde, 0x7fffea, 0x3fffdd,
    0x3fffde, 0xfffff0, 0x1fffdf, 0x3fffdf, 0x7fffeb, 0x7fffec, 0x1fffe0, 0x1fffe1, 0x3fffe0,
    0x1fffe2, 0x7fffed, 0x3fffe1, 0x7fffee, 0x7fffef, 0xfffea, 0x3fffe2, 0x3fffe3, 0x3fffe4,
    0x7ffff0, 0x3fffe5, 0x3fffe6, 0x7ffff1, 0x3ffffe0, 0x3ffffe1, 0xfffeb, 0x7fff1, 0x3fffe7,
    0x7ffff2, 0x3fffe8, 0x1ffffec, 0x3ffffe2, 0x3ffffe3, 0x3ffffe4, 0x7ffffde, 0x7ffffdf,
    0x3ffffe5, 0xfffff1, 0x1ffffed, 0x7fff2, 0x1fffe3, 0x3ffffe6, 0x7ffffe0, 0x7ffffe1, 0x3ffffe7,
    0x7ffffe2, 0xfffff2, 0x1fffe4, 0x1fffe5, 0x3ffffe8, 0x3ffffe9, 0xffffffd, 0x7ffffe3, 0x7ffffe4,
    0x7ffffe5, 0xfffec, 0xfffff3, 0xfffed, 0x1fffe6, 0x3fffe9, 0x1fffe7, 0x1fffe8, 0x7ffff3,
    0x3fffea, 0x3fffeb, 0x1ffffee, 0x1ffffef, 0xfffff4, 0xfffff5, 0x3ffffea, 0x7ffff4, 0x3ffffeb,
    0x7ffffe6, 0x3ffffec, 0x3ffffed, 0x7ffffe7, 0x7ffffe8, 0x7ffffe9, 0x7ffffea, 0x7ffffeb,
    0xffffffe, 0x7ffffec, 0x7ffffed, 0x7ffffee, 0x7ffffef, 0x7fffff0, 0x3ffffee,
];

const HUFFMAN_LENGTHS: [u8; 256] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 6, 10, 10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, 5, 5,
    5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, 15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6,
    6, 5, 6, 7, 6, 5, 5, 6, 7, 7, 7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20, 22, 22, 22, 23, 22,
    23, 23, 23, 23, 23, 24, 23, 24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, 22,
    21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20,
    22, 22, 22, 23, 22, 22, 23, 26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19,
    21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27, 20, 24, 20, 21, 22, 21, 21, 23, 22,
    22, 25, 25, 24, 24, 26, 23, 26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26,
];

pub(crate) fn huffman_decode(src: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len() * 2);
    let mut acc: u64 = 0;
    let mut bits: u32 = 0;
    for &byte in src {
        acc = (acc << 8) | byte as u64;
        bits += 8;
        while bits >= 5 {
            let mut matched = None;
            for sym in 0..256usize {
                let len = HUFFMAN_LENGTHS[sym] as u32;
                if len <= bits {
                    let top = (acc >> (bits - len)) & ((1u64 << len) - 1);
                    if top == HUFFMAN_CODES[sym] as u64 {
                        matched = Some((sym as u8, len));
                        break;
                    }
                }
            }
            if let Some((sym, len)) = matched {
                out.push(sym);
                bits -= len;
                acc &= (1u64 << bits) - 1;
            } else {
                break;
            }
        }
    }
    // Remaining bits (0..=7) must be all 1s (EOS prefix).
    if bits > 7 || (bits > 0 && acc != (1u64 << bits) - 1) {
        return None;
    }
    Some(out)
}

#[cfg(test)]
pub(crate) fn huffman_encode(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc: u64 = 0;
    let mut bits: u32 = 0;
    for &b in src {
        let len = HUFFMAN_LENGTHS[b as usize] as u32;
        acc = (acc << len) | HUFFMAN_CODES[b as usize] as u64;
        bits += len;
        while bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u64 << bits) - 1;
        }
    }
    if bits > 0 {
        let pad = 8 - bits;
        out.push(((acc << pad) | ((1u64 << pad) - 1)) as u8);
    }
    out
}

fn qpack_write_int(prefix_bits: u8, first_mask: u8, mut val: usize, out: &mut Vec<u8>) {
    let max_prefix = (1usize << prefix_bits) - 1;
    if val < max_prefix {
        out.push(first_mask | val as u8);
    } else {
        out.push(first_mask | max_prefix as u8);
        val -= max_prefix;
        while val >= 128 {
            out.push((val as u8 & 0x7f) | 0x80);
            val >>= 7;
        }
        out.push(val as u8);
    }
}

fn qpack_read_int(buf: &[u8], pos: &mut usize, prefix_bits: u8) -> Option<usize> {
    let first = *buf.get(*pos)?;
    *pos += 1;
    let max_prefix = (1usize << prefix_bits) - 1;
    let mut val = (first as usize) & max_prefix;
    if val < max_prefix {
        return Some(val);
    }
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*pos)?;
        *pos += 1;
        val = val.checked_add(((b & 0x7f) as usize).checked_shl(shift)?)?;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
}

fn qpack_read_str(buf: &[u8], pos: &mut usize, prefix_bits: u8) -> Option<String> {
    let huff = (*buf.get(*pos)? & (1 << prefix_bits)) != 0;
    let len = qpack_read_int(buf, pos, prefix_bits)?;
    let slice = buf.get(*pos..*pos + len)?;
    *pos += len;
    let bytes = if huff {
        huffman_decode(slice)?
    } else {
        slice.to_vec()
    };
    String::from_utf8(bytes).ok()
}

fn qpack_static_lookup(idx: usize) -> Option<(&'static str, &'static str)> {
    Some(match idx {
        0 => (":authority", ""),
        1 => (":path", "/"),
        17 => (":method", "GET"),
        20 => (":method", "POST"),
        23 => (":scheme", "https"),
        24 => (":status", "103"),
        25 => (":status", "200"),
        26 => (":status", "304"),
        27 => (":status", "404"),
        28 => (":status", "503"),
        46 => ("content-type", "application/json"),
        47 => ("content-type", "application/octet-stream"),
        52 => ("content-type", "text/plain"),
        53 => ("content-type", "text/plain;charset=utf-8"),
        63 => (":status", "100"),
        64 => (":status", "204"),
        65 => (":status", "206"),
        66 => (":status", "302"),
        67 => (":status", "400"),
        68 => (":status", "403"),
        69 => (":status", "421"),
        70 => (":status", "425"),
        71 => (":status", "500"),
        _ => return None,
    })
}

fn qpack_static_name(idx: usize) -> Option<&'static str> {
    if let Some((name, _)) = qpack_static_lookup(idx) {
        return Some(name);
    }
    Some(match idx {
        4 => "content-length",
        5 => "cookie",
        6 => "date",
        10 => "alt-svc",
        11 => "authorization",
        29 => "accept",
        44..=54 => "content-type",
        72 => "accept-language",
        73 => "access-control-allow-credentials",
        92 => "server",
        96 => "strict-transport-security",
        _ => "",
    })
}

fn encode_auth_headers(auth: &str, cc_rx: u64, padding: &[u8]) -> Vec<u8> {
    let mut block = Vec::with_capacity(128 + auth.len() + padding.len());
    // Required Insert Count = 0, Delta Base = 0
    block.extend_from_slice(&[0x00, 0x00]);
    // :method: POST (static index 20)
    block.push(0xc0 | 20);
    // :scheme: https (static index 23)
    block.push(0xc0 | 23);
    // :authority: hysteria (static name index 0)
    block.push(0x50 | 0);
    qpack_write_int(7, 0x00, 8, &mut block);
    block.extend_from_slice(b"hysteria");
    // :path: /auth (static name index 1)
    block.push(0x50 | 1);
    qpack_write_int(7, 0x00, 5, &mut block);
    block.extend_from_slice(b"/auth");
    // Literal headers (H=0, N=0 -> 0x20 prefix 3)
    let cc_rx_str = cc_rx.to_string();
    for (name, val) in [
        ("hysteria-auth".as_bytes(), auth.as_bytes()),
        ("hysteria-cc-rx".as_bytes(), cc_rx_str.as_bytes()),
        ("hysteria-padding".as_bytes(), padding),
    ] {
        qpack_write_int(3, 0x20, name.len(), &mut block);
        block.extend_from_slice(name);
        qpack_write_int(7, 0x00, val.len(), &mut block);
        block.extend_from_slice(val);
    }
    let mut frame = Vec::with_capacity(block.len() + 10);
    encode_varint(0x01, &mut frame); // HEADERS frame
    encode_varint(block.len() as u64, &mut frame);
    frame.extend_from_slice(&block);
    frame
}

pub(crate) fn decode_h3_headers(block: &[u8]) -> Option<Vec<(String, String)>> {
    let mut pos = 0usize;
    let _ric = qpack_read_int(block, &mut pos, 8)?;
    let _base = qpack_read_int(block, &mut pos, 7)?;
    let mut headers = Vec::new();
    while pos < block.len() {
        let first = block[pos];
        if first & 0x80 != 0 {
            // Indexed Field Line (static only supported)
            let is_static = (first & 0x40) != 0;
            let idx = qpack_read_int(block, &mut pos, 6)?;
            if is_static
                && let Some((name, val)) = qpack_static_lookup(idx)
            {
                headers.push((name.to_string(), val.to_string()));
            }
        } else if first & 0x40 != 0 {
            // Literal Field Line With Name Reference
            let is_static = (first & 0x10) != 0;
            let idx = qpack_read_int(block, &mut pos, 4)?;
            let val = qpack_read_str(block, &mut pos, 7)?;
            if is_static
                && let Some(name) = qpack_static_name(idx)
                && !name.is_empty()
            {
                headers.push((name.to_string(), val));
            }
        } else if first & 0x20 != 0 {
            // Literal Field Line With Literal Name
            let name = qpack_read_str(block, &mut pos, 3)?;
            let val = qpack_read_str(block, &mut pos, 7)?;
            headers.push((name.to_ascii_lowercase(), val));
        } else {
            // Post-base indexed / literal with post-base name ref — dynamic table is disabled (0).
            return None;
        }
    }
    Some(headers)
}

// ---------------------------------------------------------------------------
// TLS verification (rustls 0.23 matching transport.rs security model)
// ---------------------------------------------------------------------------

fn rustls_config(config: &Config) -> Result<RustlsClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = RustlsClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| "Не настроить TLS Hysteria2")?;
    let mut tls = if !config.pinned_sha256.is_empty() || !config.verify_names.is_empty() {
        let names = config
            .verify_names
            .iter()
            .filter_map(|n| ServerName::try_from(n.to_str().to_string()).ok())
            .collect();
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Hy2PeerCheck {
                pins: config.pinned_sha256.clone(),
                names,
                roots: ROOTS.clone(),
                provider,
            }))
            .with_no_client_auth()
    } else if config.insecure {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Hy2Insecure(provider)))
            .with_no_client_auth()
    } else {
        builder.with_root_certificates(ROOTS.clone()).with_no_client_auth()
    };
    tls.alpn_protocols = vec![b"h3".to_vec()];
    Ok(tls)
}

fn is_ca(cert: &CertificateDer<'_>) -> bool {
    X509Certificate::from_der(cert.as_ref()).is_ok_and(|(_, parsed)| parsed.is_ca())
}

fn cert_rejected() -> rustls::Error {
    rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)
}

#[derive(Debug)]
struct Hy2PeerCheck {
    pins: Vec<[u8; 32]>,
    names: Vec<ServerName<'static>>,
    roots: Arc<RootCertStore>,
    provider: Arc<CryptoProvider>,
}

impl Hy2PeerCheck {
    fn pinned(&self, cert: &CertificateDer<'_>) -> bool {
        let hash = ring::digest::digest(&ring::digest::SHA256, cert.as_ref());
        self.pins.iter().any(|pin| pin[..] == *hash.as_ref())
    }
}

impl ServerCertVerifier for Hy2PeerCheck {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let mut roots = self.roots.clone();
        if !self.pins.is_empty() {
            if self.pinned(end_entity) {
                return Ok(ServerCertVerified::assertion());
            }
            let ca = intermediates
                .iter()
                .find(|cert| self.pinned(cert) && is_ca(cert))
                .ok_or_else(cert_rejected)?;
            let mut pinned = RootCertStore::empty();
            pinned.add(ca.clone())?;
            roots = Arc::new(pinned);
        }
        let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
            roots,
            self.provider.clone(),
        )
        .build()
        .map_err(|_| cert_rejected())?;
        if self.names.is_empty() {
            return webpki.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now);
        }
        let mut last = cert_rejected();
        for name in &self.names {
            match webpki.verify_server_cert(end_entity, intermediates, name, ocsp_response, now) {
                Ok(verified) => return Ok(verified),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            msg,
            cert,
            sig,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct Hy2Insecure(Arc<CryptoProvider>);

impl ServerCertVerifier for Hy2Insecure {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            msg,
            cert,
            sig,
            &self.0.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0
            .signature_verification_algorithms
            .supported_schemes()
    }
}

// ---------------------------------------------------------------------------
// Stream wrapper & UDP datagram reassembly
// ---------------------------------------------------------------------------

struct Hy2Stream {
    recv: RecvStream,
    send: SendStream,
}

impl AsyncRead for Hy2Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.recv), cx, buf)
    }
}

impl AsyncWrite for Hy2Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.send), cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.send), cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let _ = self.send.finish();
        Poll::Ready(Ok(()))
    }
}

struct FragBuffer {
    addr: String,
    frags: Vec<Option<Vec<u8>>>,
    received: usize,
    created: Instant,
}

struct LiveQuic {
    endpoint: Endpoint,
    conn: Connection,
    _ctrl_send: tokio::sync::Mutex<SendStream>,
    udp_enabled: bool,
    udp_routes: Arc<Mutex<HashMap<u32, mpsc::Sender<(Target, Vec<u8>)>>>>,
    next_session_id: AtomicU32,
    next_packet_id: AtomicU16,
    closed: AtomicBool,
}

impl LiveQuic {
    fn is_alive(&self) -> bool {
        !self.closed.load(Ordering::Acquire) && self.conn.close_reason().is_none()
    }
    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.conn.close(0u32.into(), b"");
            self.endpoint.close(0u32.into(), b"");
        }
    }
}

impl Drop for LiveQuic {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) struct Hy2Session {
    config: Arc<Config>,
    quic_cfg: ClientConfig,
    connect_lock: tokio::sync::Mutex<()>,
    live: Mutex<Option<Arc<LiveQuic>>>,
    stopped: AtomicBool,
}

impl Hy2Session {
    pub(crate) fn new(config: Arc<Config>) -> Result<Arc<Self>, String> {
        let Upstream::Hysteria2(_) = &config.upstream else {
            return Err("VPN: ожидался профиль Hysteria2".into());
        };
        let tls = rustls_config(&config)?;
        let quic_crypto =
            QuicClientConfig::try_from(tls).map_err(|_| "Не настроить QUIC Hysteria2")?;
        let mut quic_cfg = ClientConfig::new(Arc::new(quic_crypto));
        let mut transport = TransportConfig::default();
        transport.keep_alive_interval(Some(Duration::from_secs(10)));
        if let Ok(idle) = Duration::from_secs(30).try_into() {
            transport.max_idle_timeout(Some(idle));
        }
        transport.datagram_receive_buffer_size(Some(65536));
        transport.datagram_send_buffer_size(65536);
        quic_cfg.transport_config(Arc::new(transport));
        Ok(Arc::new(Self {
            config,
            quic_cfg,
            connect_lock: tokio::sync::Mutex::new(()),
            live: Mutex::new(None),
            stopped: AtomicBool::new(false),
        }))
    }

    fn pick_port(&self, mport: &[(u16, u16)]) -> u16 {
        if mport.is_empty() {
            return self.config.port;
        }
        let mut rnd = [0u8; 4];
        let _ = getrandom::fill(&mut rnd);
        let pick = u32::from_be_bytes(rnd) as usize;
        let (start, end) = mport[pick % mport.len()];
        let span = (end - start) as usize + 1;
        start + ((pick >> 8) % span) as u16
    }

    async fn get_or_connect(&self) -> io::Result<Arc<LiveQuic>> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(io::Error::other("[hysteria2] session stopped"));
        }
        if let Some(cur) = self.live.lock().unwrap().as_ref().filter(|q| q.is_alive()).cloned() {
            return Ok(cur);
        }
        let _guard = self.connect_lock.lock().await;
        if self.stopped.load(Ordering::Acquire) {
            return Err(io::Error::other("[hysteria2] session stopped"));
        }
        if let Some(cur) = self.live.lock().unwrap().as_ref().filter(|q| q.is_alive()).cloned() {
            return Ok(cur);
        }
        let live = self.handshake().await?;
        let mut slot = self.live.lock().unwrap();
        if self.stopped.load(Ordering::Acquire) {
            live.close();
            return Err(io::Error::other("[hysteria2] session stopped"));
        }
        *slot = Some(live.clone());
        Ok(live)
    }

    async fn handshake(&self) -> io::Result<Arc<LiveQuic>> {
        let Upstream::Hysteria2(hy2) = &self.config.upstream else {
            return Err(io::Error::other("[hysteria2] invalid upstream"));
        };
        let redact = self.config.redacted_secrets();
        let port = self.pick_port(&hy2.mport);
        let remote = tokio::net::lookup_host((self.config.host.as_str(), port))
            .await
            .map_err(|e| sanitize_err("hysteria2_dns", &e, &redact))?
            .next()
            .ok_or_else(|| io::Error::other("[hysteria2] DNS returned no addresses"))?;
        let bind_addr = if remote.is_ipv6() {
            SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
        } else {
            SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
        };
        let runtime =
            quinn::default_runtime().ok_or_else(|| io::Error::other("[hysteria2] no async runtime"))?;
        let endpoint = if let Some(psk) = &hy2.obfs_salamander {
            let std_sock = std::net::UdpSocket::bind(bind_addr)
                .map_err(|e| sanitize_err("hysteria2_udp", &e, &redact))?;
            std_sock
                .set_nonblocking(true)
                .map_err(|e| sanitize_err("hysteria2_udp", &e, &redact))?;
            let socket = Arc::new(SalamanderSocket {
                io: UdpSocket::from_std(std_sock)
                    .map_err(|e| sanitize_err("hysteria2_udp", &e, &redact))?,
                psk: psk.as_bytes().to_vec(),
            });
            Endpoint::new_with_abstract_socket(EndpointConfig::default(), None, socket, runtime)
                .map_err(|e| sanitize_err("hysteria2_quic", &e, &redact))?
        } else {
            Endpoint::client(bind_addr).map_err(|e| sanitize_err("hysteria2_udp", &e, &redact))?
        };
        let connecting = endpoint
            .connect_with(self.quic_cfg.clone(), remote, &self.config.server_name)
            .map_err(|e| sanitize_err("hysteria2_quic", &io::Error::other(e), &redact))?;
        let conn = connecting
            .await
            .map_err(|e| sanitize_err("hysteria2_tls", &io::Error::other(e), &redact))?;

        // Open HTTP/3 control stream and send SETTINGS (enable H3 datagrams, disable dynamic QPACK).
        let mut ctrl_send = conn
            .open_uni()
            .await
            .map_err(|e| sanitize_err("hysteria2_h3", &io::Error::other(e), &redact))?;
        let mut settings_payload = Vec::new();
        encode_varint(0x01, &mut settings_payload); // SETTINGS_QPACK_MAX_TABLE_CAPACITY
        encode_varint(0, &mut settings_payload);
        encode_varint(0x07, &mut settings_payload); // SETTINGS_QPACK_BLOCKED_STREAMS
        encode_varint(0, &mut settings_payload);
        encode_varint(0x33, &mut settings_payload); // SETTINGS_H3_DATAGRAM
        encode_varint(1, &mut settings_payload);
        let mut ctrl_bytes = Vec::with_capacity(settings_payload.len() + 4);
        encode_varint(0x00, &mut ctrl_bytes); // Control stream type
        encode_varint(0x04, &mut ctrl_bytes); // SETTINGS frame
        encode_varint(settings_payload.len() as u64, &mut ctrl_bytes);
        ctrl_bytes.extend_from_slice(&settings_payload);
        ctrl_send
            .write_all(&ctrl_bytes)
            .await
            .map_err(|e| sanitize_err("hysteria2_h3", &io::Error::other(e), &redact))?;

        // Perform Hysteria 2 HTTP/3 POST /auth handshake.
        let (mut auth_send, mut auth_recv) = conn
            .open_bi()
            .await
            .map_err(|e| sanitize_err("hysteria2_auth", &io::Error::other(e), &redact))?;
        let padding = random_ascii_padding(64, 256)?;
        let cc_rx = hy2.down_mbps.saturating_mul(125_000);
        let req_bytes = encode_auth_headers(&hy2.auth, cc_rx, &padding);
        auth_send
            .write_all(&req_bytes)
            .await
            .map_err(|e| sanitize_err("hysteria2_auth", &io::Error::other(e), &redact))?;
        let _ = auth_send.finish();

        // Read response frames until HEADERS (0x01).
        let headers = loop {
            let frame_type = read_varint(&mut auth_recv)
                .await
                .map_err(|e| sanitize_err("hysteria2_auth", &e, &redact))?;
            let frame_len = read_varint(&mut auth_recv)
                .await
                .map_err(|e| sanitize_err("hysteria2_auth", &e, &redact))?;
            if frame_len > MAX_H3_HEADER_BYTES as u64 {
                conn.close(0u32.into(), b"");
                return Err(io::Error::other("[hysteria2] oversized auth response"));
            }
            let mut payload = vec![0u8; frame_len as usize];
            auth_recv
                .read_exact(&mut payload)
                .await
                .map_err(|_| io::Error::other("[hysteria2] truncated auth response"))?;
            if frame_type == 0x01 {
                break decode_h3_headers(&payload)
                    .ok_or_else(|| io::Error::other("[hysteria2] invalid QPACK auth response"))?;
            }
        };
        let status = headers
            .iter()
            .find(|(k, _)| k == ":status")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        if status != "233" {
            conn.close(0u32.into(), b"");
            endpoint.close(0u32.into(), b"");
            let safe_code: String = status.chars().filter(char::is_ascii_digit).take(5).collect();
            return Err(io::Error::other(format!(
                "[hysteria2] auth failed (HTTP {safe_code})"
            )));
        }
        let udp_enabled = headers
            .iter()
            .find(|(k, _)| k == "hysteria-udp")
            .is_some_and(|(_, v)| v.eq_ignore_ascii_case("true"));

        let udp_routes: Arc<Mutex<HashMap<u32, mpsc::Sender<(Target, Vec<u8>)>>>> =
            Arc::default();

        // Drain server-initiated unidirectional streams (control/SETTINGS/QPACK) cleanly.
        let uni_conn = conn.clone();
        tokio::spawn(async move {
            while let Ok(mut s) = uni_conn.accept_uni().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 512];
                    while let Ok(Some(_)) = s.read(&mut buf).await {}
                });
            }
        });

        // Demultiplex incoming QUIC datagrams for active UDP sessions.
        if udp_enabled {
            let dgram_conn = conn.clone();
            let routes = udp_routes.clone();
            tokio::spawn(async move {
                let mut frags: HashMap<(u32, u16), FragBuffer> = HashMap::new();
                while let Ok(data) = dgram_conn.read_datagram().await {
                    if data.len() < 9 {
                        continue;
                    }
                    let session_id = u32::from_be_bytes(data[0..4].try_into().unwrap());
                    let packet_id = u16::from_be_bytes(data[4..6].try_into().unwrap());
                    let frag_id = data[6] as usize;
                    let frag_count = data[7] as usize;
                    let Some((addr_len, consumed)) = decode_varint_slice(&data[8..]) else {
                        continue;
                    };
                    let addr_start = 8 + consumed;
                    let addr_end = addr_start.saturating_add(addr_len as usize);
                    if addr_end > data.len() || frag_count == 0 || frag_id >= frag_count {
                        continue;
                    }
                    let Ok(addr_str) = std::str::from_utf8(&data[addr_start..addr_end]) else {
                        continue;
                    };
                    let payload = &data[addr_end..];
                    let assembled = if frag_count == 1 {
                        Some((addr_str.to_string(), payload.to_vec()))
                    } else {
                        let now = Instant::now();
                        frags.retain(|_, v| now.duration_since(v.created) < Duration::from_secs(5));
                        if frags.len() >= MAX_UDP_FRAG_PACKETS && !frags.contains_key(&(session_id, packet_id)) {
                            continue;
                        }
                        let entry = frags.entry((session_id, packet_id)).or_insert_with(|| FragBuffer {
                            addr: addr_str.to_string(),
                            frags: vec![None; frag_count],
                            received: 0,
                            created: now,
                        });
                        if entry.frags.len() != frag_count {
                            frags.remove(&(session_id, packet_id));
                            continue;
                        }
                        if entry.frags[frag_id].is_none() {
                            entry.frags[frag_id] = Some(payload.to_vec());
                            entry.received += 1;
                        }
                        if entry.received == frag_count {
                            let done = frags.remove(&(session_id, packet_id)).unwrap();
                            let mut merged = Vec::new();
                            for part in done.frags.into_iter().flatten() {
                                if merged.len() + part.len() > MAX_UDP_PACKET {
                                    merged.clear();
                                    break;
                                }
                                merged.extend_from_slice(&part);
                            }
                            (!merged.is_empty()).then_some((done.addr, merged))
                        } else {
                            None
                        }
                    };
                    if let Some((addr_str, body)) = assembled
                        && let Some(target) = parse_target_addr(&addr_str)
                        && let Some(tx) = routes.lock().unwrap().get(&session_id).cloned()
                    {
                        let _ = tx.try_send((target, body));
                    }
                }
            });
        }

        Ok(Arc::new(LiveQuic {
            endpoint,
            conn,
            _ctrl_send: tokio::sync::Mutex::new(ctrl_send),
            udp_enabled,
            udp_routes,
            next_session_id: AtomicU32::new(1),
            next_packet_id: AtomicU16::new(1),
            closed: AtomicBool::new(false),
        }))
    }

    pub(crate) async fn connect_tcp(&self, target: &Target) -> io::Result<BoxIo> {
        let live = self.get_or_connect().await?;
        let redact = self.config.redacted_secrets();
        let (mut send, mut recv) = match live.conn.open_bi().await {
            Ok(pair) => pair,
            Err(_) => {
                // Retry once on a fresh QUIC connection if the previous one died mid-flight.
                live.close();
                let fresh = self.get_or_connect().await?;
                fresh
                    .conn
                    .open_bi()
                    .await
                    .map_err(|e| sanitize_err("hysteria2_tcp", &io::Error::other(e), &redact))?
            }
        };
        let addr = format_target_addr(target)?;
        let padding = random_ascii_padding(32, 128)?;
        let mut req = Vec::with_capacity(addr.len() + padding.len() + 16);
        encode_varint(TCP_REQUEST_ID, &mut req);
        encode_varint(addr.len() as u64, &mut req);
        req.extend_from_slice(addr.as_bytes());
        encode_varint(padding.len() as u64, &mut req);
        req.extend_from_slice(&padding);
        send.write_all(&req)
            .await
            .map_err(|e| sanitize_err("hysteria2_tcp", &io::Error::other(e), &redact))?;

        let mut status = [0u8; 1];
        recv.read_exact(&mut status)
            .await
            .map_err(|_| io::Error::other("[hysteria2] truncated TCP response"))?;
        let msg_len = read_varint(&mut recv).await?;
        if msg_len > 4096 {
            return Err(io::Error::other("[hysteria2] oversized TCP message"));
        }
        let mut msg = vec![0u8; msg_len as usize];
        recv.read_exact(&mut msg)
            .await
            .map_err(|_| io::Error::other("[hysteria2] truncated TCP message"))?;
        let pad_len = read_varint(&mut recv).await?;
        if pad_len > 4096 {
            return Err(io::Error::other("[hysteria2] oversized TCP padding"));
        }
        let mut pad = vec![0u8; pad_len as usize];
        recv.read_exact(&mut pad)
            .await
            .map_err(|_| io::Error::other("[hysteria2] truncated TCP padding"))?;
        if status[0] != 0x00 {
            let text = String::from_utf8_lossy(&msg);
            return Err(sanitize_err(
                "hysteria2_tcp",
                &io::Error::other(text.into_owned()),
                &redact,
            ));
        }
        Ok(Box::new(Hy2Stream { recv, send }))
    }

    pub(crate) async fn associate_udp(
        &self,
        mut control: TcpStream,
        source: Target,
        limit: Arc<Semaphore>,
    ) -> io::Result<()> {
        let Ok(_permit) = limit.try_acquire_owned() else {
            crate::protocol::socks_reply(&mut control, 1).await?;
            return Ok(());
        };
        let live = match self.get_or_connect().await {
            Ok(l) if l.udp_enabled => l,
            _ => {
                crate::protocol::socks_reply(&mut control, 7).await?;
                return Ok(());
            }
        };
        let peer = control.peer_addr()?;
        let source_ip = match source.address {
            Address::Ip(ip) if ip.is_unspecified() || ip == peer.ip() => peer.ip(),
            _ => {
                crate::protocol::socks_reply(&mut control, 8).await?;
                return Ok(());
            }
        };
        let relay = Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?);
        let mut reply = vec![5, 0, 0, 1, 127, 0, 0, 1];
        reply.extend(relay.local_addr()?.port().to_be_bytes());
        control.write_all(&reply).await?;
        let mut client = (source.port != 0).then_some(SocketAddr::new(source_ip, source.port));

        let session_id = live.next_session_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::channel::<(Target, Vec<u8>)>(64);
        live.udp_routes.lock().unwrap().insert(session_id, tx);

        let relay_in = relay.clone();
        let mut packet = vec![0u8; 65_535];
        let mut last_activity = Instant::now();
        loop {
            tokio::select! {
                biased;
                _ = control.read_u8() => break,
                incoming = rx.recv() => {
                    let Some((target, payload)) = incoming else { break; };
                    if let Some(c) = client {
                        let mut frame = vec![0, 0, 0];
                        match &target.address {
                            Address::Ip(IpAddr::V4(ip)) => {
                                frame.push(1);
                                frame.extend(ip.octets());
                            }
                            Address::Ip(IpAddr::V6(ip)) => {
                                frame.push(4);
                                frame.extend(ip.octets());
                            }
                            Address::Domain(d) => {
                                frame.extend([3, d.len() as u8]);
                                frame.extend(d);
                            }
                        }
                        frame.extend(target.port.to_be_bytes());
                        frame.extend_from_slice(&payload);
                        let _ = relay_in.send_to(&frame, c).await;
                        last_activity = Instant::now();
                    }
                }
                received = relay.recv_from(&mut packet) => {
                    let (size, from) = received?;
                    if from.ip() != source_ip || client.is_some_and(|c| c != from) {
                        continue;
                    }
                    let Some((target, payload)) = crate::udp::decode(&packet[..size]) else {
                        continue;
                    };
                    client.get_or_insert(from);
                    last_activity = Instant::now();
                    let Ok(addr_str) = format_target_addr(&target) else { continue; };
                    let packet_id = live.next_packet_id.fetch_add(1, Ordering::Relaxed);
                    let mut hdr = Vec::with_capacity(12 + addr_str.len());
                    hdr.extend_from_slice(&session_id.to_be_bytes());
                    hdr.extend_from_slice(&packet_id.to_be_bytes());
                    hdr.push(0); // frag_id placeholder
                    hdr.push(1); // frag_count placeholder
                    encode_varint(addr_str.len() as u64, &mut hdr);
                    hdr.extend_from_slice(addr_str.as_bytes());
                    let max_dgram = live.conn.max_datagram_size().unwrap_or(1200);
                    let max_chunk = max_dgram.saturating_sub(hdr.len()).max(1);
                    let chunks: Vec<&[u8]> = if payload.is_empty() {
                        vec![&[]]
                    } else {
                        payload.chunks(max_chunk).collect()
                    };
                    if chunks.len() > u8::MAX as usize {
                        continue;
                    }
                    let count = chunks.len() as u8;
                    for (idx, chunk) in chunks.into_iter().enumerate() {
                        let mut dgram = hdr.clone();
                        dgram[6] = idx as u8;
                        dgram[7] = count;
                        dgram.extend_from_slice(chunk);
                        let _ = live.conn.send_datagram(Bytes::from(dgram));
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(10)) => {
                    if last_activity.elapsed() > UDP_IDLE {
                        break;
                    }
                }
            }
        }
        live.udp_routes.lock().unwrap().remove(&session_id);
        Ok(())
    }

    pub(crate) fn close(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(live) = self.live.lock().unwrap().take() {
            live.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blake2b_256_matches_rfc7693_vectors() {
        assert_eq!(
            hex::encode(blake2b_256(b"")),
            "0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8"
        );
        assert_eq!(
            hex::encode(blake2b_256(b"abc")),
            "bddd813c634239723171ef3fee98579b94964e3bb1cb3e427262c8c068d52319"
        );
    }

    #[test]
    fn salamander_round_trips_and_rejects_short_packets() {
        let psk = b"test-salamander-key";
        let salt = [1, 2, 3, 4, 5, 6, 7, 8];
        let payload = b"hello quic packet";
        let obfs = salamander_obfuscate(psk, salt, payload);
        assert_eq!(obfs.len(), payload.len() + 8);
        assert_ne!(&obfs[8..], payload);
        let mut out = [0u8; 64];
        let n = salamander_deobfuscate(psk, &obfs, &mut out).unwrap();
        assert_eq!(&out[..n], payload);
        assert!(salamander_deobfuscate(psk, &obfs[..8], &mut out).is_none());
    }

    #[test]
    fn qpack_and_huffman_decode_hy2_auth_response() {
        for s in ["233", "true", "false", "0", "hysteria-udp", "hysteria-cc-rx"] {
            let enc = huffman_encode(s.as_bytes());
            assert_eq!(huffman_decode(&enc).unwrap(), s.as_bytes(), "{s}");
        }
        let mut block = vec![0x00, 0x00];
        // :status: 233 using static name index 24 and Huffman-encoded value
        qpack_write_int(4, 0x50, 24, &mut block);
        let v = huffman_encode(b"233");
        qpack_write_int(7, 0x80, v.len(), &mut block);
        block.extend_from_slice(&v);
        // hysteria-udp: true (literal name, Huffman value)
        qpack_write_int(3, 0x20, b"hysteria-udp".len(), &mut block);
        block.extend_from_slice(b"hysteria-udp");
        let t = huffman_encode(b"true");
        qpack_write_int(7, 0x80, t.len(), &mut block);
        block.extend_from_slice(&t);
        let headers = decode_h3_headers(&block).unwrap();
        assert_eq!(
            headers,
            vec![
                (":status".into(), "233".into()),
                ("hysteria-udp".into(), "true".into()),
            ]
        );
    }

    #[test]
    fn target_addr_round_trips_ipv4_ipv6_and_domain() {
        for (addr, expected) in [
            (
                Target { address: Address::Ip("1.2.3.4".parse().unwrap()), port: 443 },
                "1.2.3.4:443",
            ),
            (
                Target { address: Address::Ip("2001:db8::1".parse().unwrap()), port: 8443 },
                "[2001:db8::1]:8443",
            ),
            (
                Target { address: Address::Domain(b"example.org".to_vec()), port: 80 },
                "example.org:80",
            ),
        ] {
            let formatted = format_target_addr(&addr).unwrap();
            assert_eq!(formatted, expected);
            assert_eq!(parse_target_addr(&formatted).unwrap(), addr);
        }
    }
}
