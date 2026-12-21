//! A small websocket server (RFC 6455) for the tests of the websocket
//! client: `tests/websocket_client.rs` and `tests/graphics.rs` include it
//! with `#[path = "support/websocket.rs"] mod websocket;`.
//!
//! It answers the handshake with the first protocol asked for, then sends a
//! first text: the `Authorization` header it got. It echoes text and binary
//! messages, and for these texts: `ping` sends a ping and answers `pong
//! seen` once the client's pong came back; `fragments` sends one text in
//! three frames; `close` closes with code 4000 and the reason `done`;
//! `drop` ends the connection without closing. `/refused` answers 403.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

/// SHA-1 (FIPS 180-4), for the handshake's accept key.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut message = data.to_vec();
    let bits = (data.len() as u64) * 8;
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for chunk in message.chunks(64) {
        let mut w = [0u32; 80];
        for (index, word) in chunk.chunks(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 20];
    for (index, word) in h.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(value >> (18 - 6 * index) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A frame from the server: not masked.
fn frame(opcode: u8, final_frame: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![if final_frame { 0x80 } else { 0 } | opcode];
    if payload.len() < 126 {
        out.push(payload.len() as u8);
    } else if payload.len() <= 0xFFFF {
        out.push(126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// A frame from the client, which must be masked: its opcode and payload.
fn read_frame(reader: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head).ok()?;
    assert!(head[1] & 0x80 != 0, "a client's frames are masked");
    assert!(head[0] & 0x80 != 0, "the client sends whole messages");
    let mut length = u64::from(head[1] & 0x7F);
    if length == 126 {
        let mut two = [0u8; 2];
        reader.read_exact(&mut two).ok()?;
        length = u64::from(u16::from_be_bytes(two));
    } else if length == 127 {
        let mut eight = [0u8; 8];
        reader.read_exact(&mut eight).ok()?;
        length = u64::from_be_bytes(eight);
    }
    let mut mask = [0u8; 4];
    reader.read_exact(&mut mask).ok()?;
    let mut payload = vec![0u8; length as usize];
    reader.read_exact(&mut payload).ok()?;
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index % 4];
    }
    Some((head[0] & 0x0F, payload))
}

/// Starts the server: its base URL, `ws://127.0.0.1:port`.
pub fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let base = format!("ws://{}", listener.local_addr().expect("an address"));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || answer(stream));
        }
    });
    base
}

fn answer(stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("a stream"));
    let mut stream = stream;
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let mut key = String::new();
    let mut protocol = None;
    let mut authorization = String::from("none");
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            let value = value.trim().to_string();
            match name.trim().to_lowercase().as_str() {
                "sec-websocket-key" => key = value,
                "sec-websocket-protocol" => {
                    protocol = value
                        .split(',')
                        .next()
                        .map(|first| first.trim().to_string())
                }
                "authorization" => authorization = value,
                _ => {}
            }
        }
    }
    if path == "/refused" {
        let _ = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let accept = base64(&sha1(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ));
    let chosen = protocol
        .map(|protocol| format!("Sec-WebSocket-Protocol: {protocol}\r\n"))
        .unwrap_or_default();
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n{chosen}\r\n"
        )
        .as_bytes(),
    );
    let _ = stream.write_all(&frame(1, true, format!("auth: {authorization}").as_bytes()));
    while let Some((opcode, payload)) = read_frame(&mut reader) {
        match opcode {
            1 => match payload.as_slice() {
                b"ping" => {
                    let _ = stream.write_all(&frame(9, true, b"are you there"));
                    match read_frame(&mut reader) {
                        Some((10, answer)) if answer == b"are you there" => {
                            let _ = stream.write_all(&frame(1, true, b"pong seen"));
                        }
                        _ => {
                            let _ = stream.write_all(&frame(1, true, b"no pong"));
                        }
                    }
                }
                b"fragments" => {
                    let _ = stream.write_all(&frame(1, false, b"one "));
                    let _ = stream.write_all(&frame(0, false, b"two "));
                    let _ = stream.write_all(&frame(0, true, b"three"));
                }
                b"close" => {
                    let mut close = 4000u16.to_be_bytes().to_vec();
                    close.extend_from_slice(b"done");
                    let _ = stream.write_all(&frame(8, true, &close));
                }
                b"drop" => return,
                _ => {
                    let _ = stream.write_all(&frame(1, true, &payload));
                }
            },
            2 => {
                let _ = stream.write_all(&frame(2, true, &payload));
            }
            8 => {
                // The client closed: the same code back, then the end.
                let _ = stream.write_all(&frame(8, true, &payload[..payload.len().min(2)]));
                return;
            }
            _ => {}
        }
    }
}
