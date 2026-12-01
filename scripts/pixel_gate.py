"""按 pixelmatch 的 YIQ 距离执行 T01 视觉门禁。门槛 threshold=0.15，maxDiffPixelRatio=0.005。"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image

THRESHOLD = 0.15
MAX_RATIO = 0.005
MAX_DELTA = 35215 * THRESHOLD * THRESHOLD


def delta(left: np.ndarray, right: np.ndarray) -> np.ndarray:
    rgb1 = left.astype(np.float64)
    rgb2 = right.astype(np.float64)
    def yiq(rgb: np.ndarray) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
        r, g, b = rgb[:, :, 0], rgb[:, :, 1], rgb[:, :, 2]
        y = r * 0.29889531 + g * 0.58662247 + b * 0.11448223
        i = r * 0.59597799 - g * 0.27417610 - b * 0.32180189
        q = r * 0.21147017 - g * 0.52261711 + b * 0.31114694
        return y, i, q
    y1, i1, q1 = yiq(rgb1)
    y2, i2, q2 = yiq(rgb2)
    dy, di, dq = y1 - y2, i1 - i2, q1 - q2
    return 0.5053 * dy * dy + 0.299 * di * di + 0.1957 * dq * dq


def compare(left: Path, right: Path) -> tuple[int, float, float, int]:
    a = np.asarray(Image.open(left).convert("RGB"))
    b = np.asarray(Image.open(right).convert("RGB"))
    if a.shape != b.shape:
        raise SystemExit(f"尺寸不同 {left.name} {a.shape} {b.shape}")
    raw = np.abs(a.astype(np.int16) - b.astype(np.int16))
    different = int(np.count_nonzero(delta(a, b) > MAX_DELTA))
    ratio = different / (a.shape[0] * a.shape[1])
    return different, ratio, float(raw.mean()), int(raw.max())


def main() -> int:
    if sys.argv[1] == "--negative":
        source = Path(sys.argv[2])
        image = np.asarray(Image.open(source).convert("RGB")).copy()
        image[:160, :160] = (220, 20, 20)
        bad = source.with_name("negative-layout.png")
        Image.fromarray(image).save(bad)
        different, ratio, _mean, _max = compare(source, bad)
        if ratio <= MAX_RATIO:
            print(f"负例没有失败 ratio={ratio}")
            return 1
        print(f"negative ok ratio={ratio:.4f} pixels={different}")
        return 0
    failures = []
    for index in range(1, len(sys.argv), 2):
        left, right = Path(sys.argv[index]), Path(sys.argv[index + 1])
        if not left.is_file() or not right.is_file():
            print(f"缺图 {left} {right}")
            return 1
        different, ratio, raw_mean, raw_max = compare(left, right)
        print(f"{left.name} yiq_pixels={different} ratio={ratio:.6f} raw_mean={raw_mean:.4f} raw_max={raw_max}")
        if ratio > MAX_RATIO:
            failures.append(left.name)
    if failures:
        print("超过门槛 " + ",".join(failures))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
