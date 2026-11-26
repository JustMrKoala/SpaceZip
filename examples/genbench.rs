//! Generates a benchmark archive: `cargo run --release --example genbench -- <out.zip>`
//!
//! Contents (about 2.6 GB uncompressed, about 2.0 GB archive):
//! - 16 incompressible files of 112 MiB (deflated, so the decoder falls back to near stored size)
//! - 6 text files of 96 MiB (deflated, compress well)
//! - 2000 small text files of 48 KiB in subfolders (tests per-file overhead)

use std::fs::File;
use std::io::{BufWriter, Write};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn random_chunk(x: &mut u64, buf: &mut [u8]) {
    for c in buf.chunks_exact_mut(8) {
        *x ^= *x << 13;
        *x ^= *x >> 7;
        *x ^= *x << 17;
        c.copy_from_slice(&x.to_le_bytes());
    }
}

const WORDS: [&str; 16] = [
    "archief", "schijf", "ruimte", "bestand", "uitpakken", "kat", "mat", "zon", "regen",
    "fiets", "brug", "water", "molen", "kaas", "tulp", "gracht",
];

fn text_chunk(x: &mut u64, buf: &mut Vec<u8>, len: usize) {
    buf.clear();
    while buf.len() < len {
        *x ^= *x << 13;
        *x ^= *x >> 7;
        *x ^= *x << 17;
        buf.extend_from_slice(WORDS[(*x % 16) as usize].as_bytes());
        buf.push(if *x % 11 == 0 { b'\n' } else { b' ' });
    }
    buf.truncate(len);
}

fn main() {
    let out = std::env::args().nth(1).expect("gebruik: genbench <out.zip>");
    let mut w = ZipWriter::new(BufWriter::with_capacity(1 << 20, File::create(&out).unwrap()));
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1))
        .large_file(true);
    let mut x = 0x1234_5678_9abc_def1u64;
    let mut buf = vec![0u8; 1 << 20];
    let mut text = Vec::with_capacity(1 << 20);

    for i in 0..16 {
        w.start_file(format!("random/r{i:02}.bin"), opts).unwrap();
        for _ in 0..112 {
            random_chunk(&mut x, &mut buf);
            w.write_all(&buf).unwrap();
        }
        eprintln!("random {i}");
    }
    for i in 0..6 {
        w.start_file(format!("text/t{i}.txt"), opts).unwrap();
        for _ in 0..96 {
            text_chunk(&mut x, &mut text, 1 << 20);
            w.write_all(&text).unwrap();
        }
        eprintln!("text {i}");
    }
    let small = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1));
    for i in 0..2000 {
        w.start_file(format!("klein/{:02}/f{i:04}.txt", i % 40), small).unwrap();
        text_chunk(&mut x, &mut text, 48 * 1024);
        w.write_all(&text).unwrap();
    }
    w.finish().unwrap().flush().unwrap();
}
