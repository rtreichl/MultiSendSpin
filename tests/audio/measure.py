"""Compares monitor recordings with the test signal. Prints one JSON object.

Usage: measure.py OUT_DIR SINK...
"""

import json
import sys
from pathlib import Path

import numpy as np

from signal_source import RATE, signal

WINDOW = RATE // 5  # 200 ms
SEARCH = RATE // 10  # up to 100 ms early or late
LEVEL = 0.1  # RMS of the test signal at full volume


def frame_clock(path: Path) -> tuple[float, float, float]:
    """Fit when each recorded frame was heard. Return start_us, us per frame, scatter in ms."""
    rows = np.loadtxt(path)
    frame, now, sink, source = rows.T
    base = now[0]
    heard = now - base + sink - source
    keep = np.ones(len(frame), bool)
    for _ in range(3):  # late timing replies are outliers
        slope, start = np.polyfit(frame[keep], heard[keep], 1)
        error = np.abs(heard - start - slope * frame)
        keep = error <= np.percentile(error, 80)
    return base + start, slope, np.percentile(error, 80) / 1000


def locate(chunk: np.ndarray, ref: np.ndarray) -> tuple[float, float]:
    """Return where in ref the chunk fits best (sub-sample) and how alike they are (0 to 1)."""
    size = len(ref) + len(chunk)
    corr = np.fft.irfft(np.fft.rfft(ref, size) * np.conj(np.fft.rfft(chunk, size)), size)
    corr = corr[: len(ref) - len(chunk) + 1]
    i = int(np.argmax(corr))
    match = ref[i : i + len(chunk)]
    alike = corr[i] / (np.linalg.norm(match) * np.linalg.norm(chunk) + 1e-9)
    if 0 < i < len(corr) - 1:
        a, b, c = corr[i - 1 : i + 2]
        return i + (a - c) / (2 * (a - 2 * b + c)), alike
    return float(i), alike


def analyse(out: Path, sink: str, ref: np.ndarray, play_start_us: int) -> tuple[dict, np.ndarray]:
    audio = np.fromfile(out / f"{sink}.f32", dtype="<f4").reshape(-1, 2)
    start_us, us_per_frame, scatter_ms = frame_clock(out / f"{sink}.idx")
    late_ms, alike = [], []
    for pos in range(0, len(audio) - WINDOW, WINDOW):
        expected = (start_us + pos * us_per_frame - play_start_us) * RATE / 1e6
        first = round(expected) - SEARCH
        if first < 0 or first + WINDOW + 2 * SEARCH > len(ref):
            continue
        area = ref[first : first + WINDOW + 2 * SEARCH]
        found = [locate(audio[pos : pos + WINDOW, ch], area[:, ch]) for ch in (0, 1)]
        late_ms.append((expected - first - found[0][0]) * 1000 / RATE)
        alike.append(min(found[0][1], found[1][1]))
    late, alike = np.array(late_ms), np.array(alike)
    blocks = audio[: len(audio) // 240 * 240].reshape(-1, 480)  # 5 ms
    rms = np.sqrt((blocks**2).mean(axis=1))
    # The signal has a steady level, so near silence means missing audio.
    silent = rms < 0.05 * LEVEL
    first_ms = None  # how much of the beginning is missing, if the recording saw the start
    if silent[0] and not silent.all():
        first_frame = int(np.argmin(silent)) * 240
        first_ms = round((start_us + first_frame * us_per_frame - play_start_us) / 1000)
    return {
        "first_sound_ms": first_ms,
        "level": round(float(np.sqrt((audio[len(audio) // 2 :] ** 2).mean())), 4),
        "late_ms_median": round(float(np.median(late)), 3),
        "alike_median": round(float(np.median(alike)), 4),
        "alike_min": round(float(alike.min()), 4),
        "silent_ms": int(silent.sum() * 5),
        "jumps_over_0.5ms": int((np.abs(np.diff(late)) > 0.5).sum()),
        "clock_scatter_ms": round(scatter_ms, 3),
        "windows": len(late),
    }, late


def main(out: Path, sinks: list[str]) -> None:
    ref = signal().astype(np.float32)
    play_start_us = int((out / "play_start_us").read_text())
    result, late = {}, {}
    for sink in sinks:
        result[sink], late[sink] = analyse(out, sink, ref, play_start_us)
    n = min(map(len, late.values()))
    first = late[sinks[0]][:n]
    for other in sinks[1:]:
        diff = np.abs(late[other][:n] - first)
        result[f"{sinks[0]}-{other}"] = {
            "offset_ms_median": round(float(np.median(diff)), 3),
            "offset_ms_p95": round(float(np.percentile(diff, 95)), 3),
            "offset_ms_max": round(float(diff.max()), 3),
        }
    print(json.dumps(result))


def self_check() -> None:
    ref = signal()[: RATE].astype(np.float32)[:, 0]
    pos, alike = locate(ref[5000 : 5000 + WINDOW], ref)
    assert abs(pos - 5000) < 0.01 and alike > 0.999
    _, alike = locate(np.random.default_rng(2).normal(size=WINDOW).astype(np.float32), ref)
    assert alike < 0.2


if __name__ == "__main__":
    self_check()
    main(Path(sys.argv[1]), sys.argv[2:])
