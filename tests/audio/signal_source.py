"""The test signal: different band-limited noise left and right, so every moment is unique."""

import numpy as np

RATE = 48_000
SECONDS = 150


def signal() -> np.ndarray:
    """Return int16 frames, shape (n, 2). Same samples on every call."""
    n = RATE * SECONDS
    spectrum = np.fft.rfft(np.random.default_rng(1).normal(size=(n, 2)), axis=0)
    freq = np.fft.rfftfreq(n, 1 / RATE)
    spectrum[(freq < 100) | (freq > 8_000)] = 0
    audio = np.fft.irfft(spectrum, n, axis=0)
    return np.round(audio / np.abs(audio).max() * 0.5 * 32767).astype("<i2")
