#!/usr/bin/env python3
"""Deterministic macOS audio fixture generator for Suonelo player verification.

Adapted from `core-audio-rust/scripts/make_fixtures.py`.
Generates WAV (16/24/32-bit int), FLAC (16/24-bit), ALAC (16/24-bit),
AAC (44.1/48 kHz), MP3 (44.1/48 kHz), edge-case channel fixtures (mono, 4ch),
and invalid/corrupt inputs, along with `manifest.json` containing expected
metadata and canonical source PCM SHA-256 hashes for all lossless fixtures.

Peak level is strictly capped below -20 dBFS (-24.08 dBFS) using seeded
per-channel noise so all low bits are exercised and left != right.
"""

from __future__ import annotations

import argparse
from array import array
import hashlib
import json
import math
from pathlib import Path
import random
import shutil
import struct
import subprocess
import sys

LOSSLESS_RATES = [44100, 48000, 88200, 96000, 192000]
LOSSY_RATES = [44100, 48000]
DEFAULT_DURATION_SEC = 0.5
LONG_DURATION_SEC = 3.0
BASE_SEED = 0x5EED_B17F


def generate_pcm_bytes(
    rate: int,
    bit_depth: int,
    channels: int,
    duration_sec: float,
    seed: int,
) -> tuple[bytes, int, float]:
    """Generate deterministic little-endian signed integer interleaved PCM."""
    if bit_depth not in (16, 24, 32):
        raise ValueError(f"Unsupported bit depth: {bit_depth}")
    if channels < 1:
        raise ValueError(f"Invalid channel count: {channels}")

    n_frames = int(round(rate * duration_sec))
    full_scale = float(1 << (bit_depth - 1))
    max_abs = 0

    chan_samples: list[list[int]] = []
    for ch in range(channels):
        rng = random.Random(seed ^ ((ch + 1) * 0x9E3779B97F4A7C15))
        if bit_depth == 16:
            raw = array("h")
            raw.frombytes(rng.randbytes(n_frames * 2))
            if sys.byteorder != "little":
                raw.byteswap()
            samples = [v >> 4 for v in raw]
        elif bit_depth == 24:
            raw = array("i")
            raw.frombytes(rng.randbytes(n_frames * 4))
            if sys.byteorder != "little":
                raw.byteswap()
            samples = [v >> 12 for v in raw]
        else:
            raw = array("i")
            raw.frombytes(rng.randbytes(n_frames * 4))
            if sys.byteorder != "little":
                raw.byteswap()
            samples = [v >> 4 for v in raw]

        ch_max = max(abs(min(samples)), abs(max(samples)))
        if ch_max > max_abs:
            max_abs = ch_max
        chan_samples.append(samples)

    peak_dbfs = 20.0 * math.log10(max_abs / full_scale) if max_abs > 0 else -math.inf
    if peak_dbfs > -20.0:
        raise AssertionError(f"Generated peak {peak_dbfs:.2f} dBFS exceeds -20 dBFS limit")

    if bit_depth == 16:
        interleaved = array("h", [0] * (n_frames * channels))
        for ch in range(channels):
            interleaved[ch::channels] = array("h", chan_samples[ch])
        if sys.byteorder != "little":
            interleaved.byteswap()
        pcm_bytes = interleaved.tobytes()
    elif bit_depth == 24:
        buf = bytearray(n_frames * channels * 3)
        pos = 0
        for i in range(n_frames):
            for ch in range(channels):
                v = chan_samples[ch][i] & 0xFFFFFF
                buf[pos] = v & 0xFF
                buf[pos + 1] = (v >> 8) & 0xFF
                buf[pos + 2] = (v >> 16) & 0xFF
                pos += 3
        pcm_bytes = bytes(buf)
    else:
        interleaved = array("i", [0] * (n_frames * channels))
        for ch in range(channels):
            interleaved[ch::channels] = array("i", chan_samples[ch])
        if sys.byteorder != "little":
            interleaved.byteswap()
        pcm_bytes = interleaved.tobytes()

    return pcm_bytes, n_frames, peak_dbfs


def write_wav(path: Path, pcm_bytes: bytes, rate: int, bit_depth: int, channels: int) -> None:
    """Write a standard RIFF WAVE PCM file directly (format tag 1 = PCM)."""
    bytes_per_sample = bit_depth // 8
    block_align = channels * bytes_per_sample
    byte_rate = rate * block_align
    data_size = len(pcm_bytes)
    pad_byte = b"\x00" if (data_size % 2 == 1) else b""
    riff_size = 4 + (8 + 16) + (8 + data_size + len(pad_byte))

    header = struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF",
        riff_size,
        b"WAVE",
        b"fmt ",
        16,
        1,
        channels,
        rate,
        byte_rate,
        block_align,
        bit_depth,
        b"data",
        data_size,
    )
    path.write_bytes(header + pcm_bytes + pad_byte)


def run_cmd(cmd: list[str]) -> None:
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(
            f"Command failed (exit {res.returncode}): {' '.join(cmd)}\n"
            f"stdout: {res.stdout}\nstderr: {res.stderr}"
        )


def _crc8(data: bytes) -> int:
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07) & 0xFF if (crc & 0x80) else (crc << 1) & 0xFF
    return crc


def _crc16(data: bytes) -> int:
    crc = 0
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x8005) & 0xFFFF if (crc & 0x8000) else (crc << 1) & 0xFFFF
    return crc


def _encode_utf8_int(val: int) -> bytes:
    if val < 0x80:
        return bytes((val,))
    if val < 0x800:
        return bytes((0xC0 | (val >> 6), 0x80 | (val & 0x3F)))
    if val < 0x10000:
        return bytes((0xE0 | (val >> 12), 0x80 | ((val >> 6) & 0x3F), 0x80 | (val & 0x3F)))
    raise ValueError(f"UTF-8 frame index too large: {val}")


def write_verbatim_flac(src_wav: Path, dst_flac: Path) -> None:
    """Write a spec-compliant verbatim FLAC file without ffmpeg.

    macOS `afconvert -f flac` silently emits a corrupt 42-byte file when a
    44.1 kHz input has fewer than 4608 frames (e.g. 0.1 s tests).
    """
    raw = src_wav.read_bytes()
    offset = 12
    channels = rate = depth = 0
    pcm = None
    while offset + 8 <= len(raw):
        cid = raw[offset : offset + 4]
        csz = struct.unpack_from("<I", raw, offset + 4)[0]
        offset += 8
        if cid == b"fmt ":
            _, channels, rate, _, _, depth = struct.unpack_from("<HHIIHH", raw, offset)
        elif cid == b"data":
            pcm = raw[offset : offset + csz]
        offset += csz + (csz % 2)
    if pcm is None or channels not in (1, 2) or depth not in (16, 24):
        raise RuntimeError(f"Unsupported WAV for verbatim FLAC fallback: {src_wav}")

    bps_bytes = depth // 8
    frame_bytes = channels * bps_bytes
    total_frames = len(pcm) // frame_bytes
    block_size = 4096
    packed = (rate << 44) | ((channels - 1) << 41) | ((depth - 1) << 36) | total_frames
    streaminfo = struct.pack(">HH", block_size, block_size) + b"\x00" * 6 + struct.pack(">Q", packed)
    streaminfo += hashlib.md5(pcm).digest()

    out = bytearray(b"fLaC\x80\x00\x00\x22" + streaminfo)
    ch_assign = 0 if channels == 1 else 1
    bps_code = 4 if depth == 16 else 6
    hdr_b3 = (ch_assign << 4) | (bps_code << 1)

    frame_idx = 0
    pos_frames = 0
    while pos_frames < total_frames:
        n = min(block_size, total_frames - pos_frames)
        header = bytearray((0xFF, 0xF8, 0x70, hdr_b3))
        header.extend(_encode_utf8_int(frame_idx))
        header.extend(struct.pack(">H", n - 1))
        header.append(_crc8(header))
        frame = bytearray(header)
        base = pos_frames * frame_bytes
        for ch in range(channels):
            frame.append(0x02)  # VERBATIM subframe, no wasted bits
            ch_base = base + ch * bps_bytes
            if bps_bytes == 2:
                for i in range(n):
                    p = ch_base + i * frame_bytes
                    frame.append(pcm[p + 1])
                    frame.append(pcm[p])
            else:
                for i in range(n):
                    p = ch_base + i * frame_bytes
                    frame.append(pcm[p + 2])
                    frame.append(pcm[p + 1])
                    frame.append(pcm[p])
        frame.extend(struct.pack(">H", _crc16(frame)))
        out.extend(frame)
        pos_frames += n
        frame_idx += 1
    dst_flac.write_bytes(out)


def encode_flac(ffmpeg: str | None, afconvert: str | None, src_wav: Path, dst_flac: Path) -> None:
    if ffmpeg:
        run_cmd([ffmpeg, "-y", "-v", "error", "-i", str(src_wav), "-c:a", "flac", str(dst_flac)])
    elif afconvert:
        write_verbatim_flac(src_wav, dst_flac)
    else:
        raise RuntimeError("No FLAC encoder available")


def encode_alac(ffmpeg: str | None, afconvert: str | None, src_wav: Path, dst_m4a: Path) -> None:
    if ffmpeg:
        run_cmd([ffmpeg, "-y", "-v", "error", "-i", str(src_wav), "-c:a", "alac", str(dst_m4a)])
    elif afconvert:
        run_cmd([afconvert, "-f", "m4af", "-d", "alac", str(src_wav), str(dst_m4a)])
    else:
        raise RuntimeError("No ALAC encoder available")


def encode_aac(ffmpeg: str | None, afconvert: str | None, src_wav: Path, dst_m4a: Path) -> None:
    if ffmpeg:
        run_cmd(
            [
                ffmpeg,
                "-y",
                "-v",
                "error",
                "-i",
                str(src_wav),
                "-c:a",
                "aac",
                "-b:a",
                "256k",
                str(dst_m4a),
            ]
        )
    elif afconvert:
        run_cmd([afconvert, "-f", "m4af", "-d", "aac", "-b", "256000", str(src_wav), str(dst_m4a)])
    else:
        raise RuntimeError("No AAC encoder available")


def push_bits(buf: bytearray, bit_pos: int, val: int, bits: int) -> int:
    for i in range(bits - 1, -1, -1):
        if (val >> i) & 1:
            buf[bit_pos // 8] |= 1 << (7 - (bit_pos % 8))
        bit_pos += 1
    return bit_pos


def write_synthetic_mp3(dst_mp3: Path, rate: int, channels: int, duration_sec: float) -> None:
    """Write minimal playable MPEG1 Layer III frames without ffmpeg or lame."""
    if rate == 44100:
        sr_bits, frame_len = 0, 417
    elif rate == 48000:
        sr_bits, frame_len = 1, 384
    else:
        raise ValueError(f"Unsupported synthetic MP3 sample rate: {rate}")
    if channels not in (1, 2):
        raise ValueError(f"Unsupported synthetic MP3 channel count: {channels}")

    frame_count = max(8, math.ceil(rate * duration_sec / 1152))
    header_b2 = (0x9 << 4) | (sr_bits << 2)  # 128 kbps, no padding
    header_b3 = 0xC4 if channels == 1 else 0x04  # mono or stereo, original bit set
    out = bytearray(frame_count * frame_len)
    for idx in range(frame_count):
        frame = bytearray(frame_len)
        frame[:4] = bytes((0xFF, 0xFB, header_b2, header_b3))
        bp = 32
        bp = push_bits(frame, bp, 0, 9)  # main_data_begin
        bp = push_bits(frame, bp, 0, 5 if channels == 1 else 3)  # private_bits
        bp = push_bits(frame, bp, 0, 4 * channels)  # scfsi
        for gr in range(2):
            for ch in range(channels):
                gain = 175 + ((idx * 3 + gr + ch * 5) % 35)
                bp = push_bits(frame, bp, 8, 12)  # part2_3_length = 8 bits
                bp = push_bits(frame, bp, 0, 9)  # big_values = 0
                bp = push_bits(frame, bp, gain, 8)  # global_gain
                bp = push_bits(frame, bp, 0, 4)  # scalefac_compress
                bp = push_bits(frame, bp, 0, 1)  # window_switching_flag
                bp = push_bits(frame, bp, 0, 15)  # table_select
                bp = push_bits(frame, bp, 0, 7)  # region0/1
                bp = push_bits(frame, bp, 0, 2)  # preflag, scalefac_scale
                bp = push_bits(frame, bp, 1, 1)  # count1table_select = 1 (quadtable B)
        # Main data starts immediately after side info; zero bytes decode to nonzero quads.
        out[idx * frame_len : (idx + 1) * frame_len] = frame
    dst_mp3.write_bytes(out)


def encode_mp3(
    ffmpeg: str | None,
    lame: str | None,
    src_wav: Path,
    dst_mp3: Path,
    rate: int,
    channels: int,
    duration_sec: float,
) -> None:
    if ffmpeg:
        run_cmd(
            [
                ffmpeg,
                "-y",
                "-v",
                "error",
                "-i",
                str(src_wav),
                "-c:a",
                "libmp3lame",
                "-b:a",
                "192k",
                str(dst_mp3),
            ]
        )
    elif lame:
        run_cmd([lame, "--quiet", "-b", "192", str(src_wav), str(dst_mp3)])
    else:
        write_synthetic_mp3(dst_mp3, rate, channels, duration_sec)


def verify_lossless_roundtrip(
    ffmpeg: str | None,
    afconvert: str | None,
    encoded_path: Path,
    expected_sha256: str,
    bit_depth: int,
    tmp_dir: Path,
) -> None:
    """Decode encoded FLAC/ALAC back to WAV and confirm SHA-256 matches."""
    decoded_wav = tmp_dir / f"verify_{encoded_path.name}.wav"
    if ffmpeg:
        pcm_codec = f"pcm_s{bit_depth}le"
        run_cmd(
            [
                ffmpeg,
                "-y",
                "-v",
                "error",
                "-i",
                str(encoded_path),
                "-c:a",
                pcm_codec,
                str(decoded_wav),
            ]
        )
    elif afconvert:
        run_cmd([afconvert, "-f", "WAVE", "-d", f"LEI{bit_depth}", str(encoded_path), str(decoded_wav)])
    else:
        raise RuntimeError("No decoder available for lossless round-trip verification")
    data = decoded_wav.read_bytes()
    decoded_wav.unlink(missing_ok=True)
    offset = 12
    pcm = None
    while offset + 8 <= len(data):
        chunk_id = data[offset : offset + 4]
        chunk_size = struct.unpack_from("<I", data, offset + 4)[0]
        offset += 8
        if chunk_id == b"data":
            pcm = data[offset : offset + chunk_size]
            break
        offset += chunk_size + (chunk_size % 2)
    if pcm is None:
        raise RuntimeError(f"Round-trip WAV for {encoded_path} missing data chunk")
    actual_sha = hashlib.sha256(pcm).hexdigest()
    if actual_sha != expected_sha256:
        raise RuntimeError(
            f"Lossless round-trip mismatch for {encoded_path.name}: "
            f"expected {expected_sha256}, got {actual_sha}"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate deterministic macOS audio test fixtures.")
    parser.add_argument(
        "--out",
        type=Path,
        required=True,
        help="Output directory for generated fixtures and manifest.json",
    )
    parser.add_argument(
        "--duration",
        type=float,
        default=DEFAULT_DURATION_SEC,
        help=f"Duration in seconds for standard fixtures (default: {DEFAULT_DURATION_SEC})",
    )
    parser.add_argument(
        "--long-duration",
        type=float,
        default=LONG_DURATION_SEC,
        help=f"Duration in seconds for long fixtures (default: {LONG_DURATION_SEC})",
    )
    parser.add_argument(
        "--no-verify-roundtrip",
        action="store_false",
        dest="verify_roundtrip",
        default=True,
        help="Skip FLAC/ALAC round-trip SHA-256 verification via afconvert",
    )
    args = parser.parse_args()

    afconvert = shutil.which("afconvert")
    ffmpeg = shutil.which("ffmpeg")
    lame = shutil.which("lame")
    if not ffmpeg and not afconvert:
        print("Error: Neither `ffmpeg` nor `afconvert` was found in PATH.", file=sys.stderr)
        return 1

    out_dir: Path = args.out.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    tmp_dir = out_dir / ".tmp"
    tmp_dir.mkdir(exist_ok=True)

    entries: list[dict[str, object]] = []
    wav_cache: dict[tuple[int, int, int, float], tuple[Path, str, int, float]] = {}

    def ensure_wav(
        rate: int,
        depth: int,
        channels: int,
        duration: float,
        filename: str,
        seed_salt: int,
    ) -> tuple[Path, str, int, float]:
        key = (rate, depth, channels, duration)
        wav_path = out_dir / filename
        if key in wav_cache and wav_cache[key][0] == wav_path:
            return wav_cache[key]
        seed = BASE_SEED ^ (rate * 31) ^ (depth * 997) ^ (channels * 7919) ^ seed_salt
        pcm_bytes, n_frames, peak_dbfs = generate_pcm_bytes(rate, depth, channels, duration, seed)
        write_wav(wav_path, pcm_bytes, rate, depth, channels)
        sha = hashlib.sha256(pcm_bytes).hexdigest()
        info = (wav_path, sha, n_frames, peak_dbfs)
        wav_cache[key] = info
        return info

    for depth in (16, 24, 32):
        for rate in LOSSLESS_RATES:
            fname = f"wav_{depth}bit_{rate}hz_2ch.wav"
            _, sha, n_frames, peak_dbfs = ensure_wav(rate, depth, 2, args.duration, fname, 1)
            entries.append(
                {
                    "file": fname,
                    "codec": "WAV",
                    "lossless": True,
                    "rate": rate,
                    "depth": depth,
                    "channels": 2,
                    "frames": n_frames,
                    "peak_dbfs": round(peak_dbfs, 2),
                    "pcm_sha256": sha,
                    "valid": True,
                    "kind": "standard",
                }
            )

    for depth in (16, 24):
        fname = f"wav_{depth}bit_48000hz_1ch.wav"
        _, sha, n_frames, peak_dbfs = ensure_wav(48000, depth, 1, args.duration, fname, 2)
        entries.append(
            {
                "file": fname,
                "codec": "WAV",
                "lossless": True,
                "rate": 48000,
                "depth": depth,
                "channels": 1,
                "frames": n_frames,
                "peak_dbfs": round(peak_dbfs, 2),
                "pcm_sha256": sha,
                "valid": True,
                "kind": "mono",
            }
        )

    fname_4ch = "wav_16bit_48000hz_4ch.wav"
    _, sha_4ch, frames_4ch, peak_4ch = ensure_wav(48000, 16, 4, args.duration, fname_4ch, 3)
    entries.append(
        {
            "file": fname_4ch,
            "codec": "WAV",
            "lossless": True,
            "rate": 48000,
            "depth": 16,
            "channels": 4,
            "frames": frames_4ch,
            "peak_dbfs": round(peak_4ch, 2),
            "pcm_sha256": sha_4ch,
            "valid": True,
            "kind": "unsupported_channels",
        }
    )

    for fname_long, rate, depth, salt in [
        ("wav_16bit_48000hz_2ch_long.wav", 48000, 16, 4),
        ("wav_24bit_96000hz_2ch_long.wav", 96000, 24, 5),
    ]:
        _, sha_long, frames_long, peak_long = ensure_wav(
            rate, depth, 2, args.long_duration, fname_long, salt
        )
        entries.append(
            {
                "file": fname_long,
                "codec": "WAV",
                "lossless": True,
                "rate": rate,
                "depth": depth,
                "channels": 2,
                "frames": frames_long,
                "peak_dbfs": round(peak_long, 2),
                "pcm_sha256": sha_long,
                "valid": True,
                "kind": "long",
            }
        )

    for depth in (16, 24):
        for rate in LOSSLESS_RATES:
            src_wav, sha, n_frames, peak_dbfs = wav_cache[(rate, depth, 2, args.duration)]
            fname = f"flac_{depth}bit_{rate}hz_2ch.flac"
            dst = out_dir / fname
            encode_flac(ffmpeg, afconvert, src_wav, dst)
            if args.verify_roundtrip:
                verify_lossless_roundtrip(ffmpeg, afconvert, dst, sha, depth, tmp_dir)
            entries.append(
                {
                    "file": fname,
                    "codec": "FLAC",
                    "lossless": True,
                    "rate": rate,
                    "depth": depth,
                    "channels": 2,
                    "frames": n_frames,
                    "peak_dbfs": round(peak_dbfs, 2),
                    "pcm_sha256": sha,
                    "valid": True,
                    "kind": "standard",
                }
            )

    for depth in (16, 24):
        for rate in LOSSLESS_RATES:
            src_wav, sha, n_frames, peak_dbfs = wav_cache[(rate, depth, 2, args.duration)]
            fname = f"alac_{depth}bit_{rate}hz_2ch.m4a"
            dst = out_dir / fname
            encode_alac(ffmpeg, afconvert, src_wav, dst)
            if args.verify_roundtrip:
                verify_lossless_roundtrip(ffmpeg, afconvert, dst, sha, depth, tmp_dir)
            entries.append(
                {
                    "file": fname,
                    "codec": "ALAC",
                    "lossless": True,
                    "rate": rate,
                    "depth": depth,
                    "channels": 2,
                    "frames": n_frames,
                    "peak_dbfs": round(peak_dbfs, 2),
                    "pcm_sha256": sha,
                    "valid": True,
                    "kind": "standard",
                }
            )

    for rate in LOSSY_RATES:
        src_wav, _, n_frames, peak_dbfs = wav_cache[(rate, 16, 2, args.duration)]
        fname = f"aac_{rate}hz_2ch.m4a"
        encode_aac(ffmpeg, afconvert, src_wav, out_dir / fname)
        entries.append(
            {
                "file": fname,
                "codec": "AAC",
                "lossless": False,
                "rate": rate,
                "depth": None,
                "channels": 2,
                "frames": n_frames,
                "peak_dbfs": round(peak_dbfs, 2),
                "pcm_sha256": None,
                "valid": True,
                "kind": "standard",
            }
        )

    for rate in LOSSY_RATES:
        src_wav, _, n_frames, peak_dbfs = wav_cache[(rate, 16, 2, args.duration)]
        fname = f"mp3_{rate}hz_2ch.mp3"
        encode_mp3(ffmpeg, lame, src_wav, out_dir / fname, rate, 2, args.duration)
        entries.append(
            {
                "file": fname,
                "codec": "MP3",
                "lossless": False,
                "rate": rate,
                "depth": None,
                "channels": 2,
                "frames": n_frames,
                "peak_dbfs": round(peak_dbfs, 2),
                "pcm_sha256": None,
                "valid": True,
                "kind": "standard",
            }
        )

    valid_wav_bytes = (out_dir / "wav_16bit_48000hz_2ch.wav").read_bytes()
    valid_flac_bytes = (out_dir / "flac_16bit_48000hz_2ch.flac").read_bytes()
    for name, payload, kind in [
        ("bad_empty.wav", b"", "bad_empty"),
        ("bad_truncated.wav", valid_wav_bytes[:128], "bad_truncated"),
        ("bad_truncated.flac", valid_flac_bytes[:128], "bad_truncated"),
        ("bad_wrong_ext.flac", valid_wav_bytes, "bad_wrong_extension"),
        ("bad_wrong_ext.txt", valid_wav_bytes, "bad_wrong_extension"),
    ]:
        (out_dir / name).write_bytes(payload)
        entries.append(
            {
                "file": name,
                "codec": None,
                "lossless": False,
                "rate": None,
                "depth": None,
                "channels": None,
                "frames": None,
                "peak_dbfs": None,
                "pcm_sha256": None,
                "valid": False,
                "kind": kind,
            }
        )

    shutil.rmtree(tmp_dir, ignore_errors=True)

    manifest = {
        "seed": BASE_SEED,
        "duration_sec": args.duration,
        "long_duration_sec": args.long_duration,
        "pcm_layout": "little-endian signed packed integer, interleaved channels",
        "mp3_encoder": (
            "ffmpeg (libmp3lame)" if ffmpeg else ("lame" if lame else "synthetic-mpeg1-l3")
        ),
        "fixtures": entries,
    }
    manifest_path = out_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Generated {len(entries)} fixtures and {manifest_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
