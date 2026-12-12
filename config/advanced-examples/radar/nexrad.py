"""Read public Level II chunks and reduce radar rays to a polar display grid."""

import base64
import io
import re
import xml.etree.ElementTree as ET

import numpy as np
from metpy.io import Level2File

BUCKET = "https://unidata-nexrad-level2-chunks.s3.amazonaws.com/"
RANGE_KM = 160


async def listing(http, prefix, folders=False):
    params = {"list-type": "2", "prefix": prefix}
    if folders:
        params["delimiter"] = "/"
    async with http.get(BUCKET, params=params) as response:
        response.raise_for_status()
        root = ET.fromstring(await response.read())
    if root.findtext("{*}IsTruncated") == "true":
        raise ValueError("Incomplete S3 listing")
    path = "{*}CommonPrefixes/{*}Prefix" if folders else "{*}Contents/{*}Key"
    return [item.text for item in root.findall(path)]


def candidates(numbers):
    """Volume numbers wrap from 999 to 1. Try intact runs before aging fragments."""

    def streak(n):
        count = 0
        while n in numbers and count < 999:
            count += 1
            n = (n - 2) % 999 + 1
        return count

    ends = [n for n in numbers if n % 999 + 1 not in numbers]
    return sorted(ends, key=streak, reverse=True)


async def parts(http, site, number):
    keys = await listing(http, f"{site}/{number}/")
    pattern = re.compile(r"(\d{8}-\d{6})-(\d+)-([SIE])")
    volumes = {}
    for key in keys:
        match = pattern.fullmatch(key.split("/")[-1])
        if match:
            stamp, seq, kind = match.groups()
            volumes.setdefault(stamp, {})[int(seq)] = (key, kind)
    for stamp in sorted(volumes, reverse=True):
        if volumes[stamp].get(1, (None, None))[1] == "S":
            return stamp, volumes[stamp]
    return None, {}


async def discover(http, site):
    folders = await listing(http, site + "/", folders=True)
    numbers = {int(key.split("/")[1]) for key in folders if key.split("/")[1].isdigit()}
    for number in candidates(numbers)[:5]:
        stamp, objects = await parts(http, site, number)
        if stamp:
            return number, stamp, objects
    raise ValueError("No recent volume with an opening record")


def decode(raw):
    """Keep the strongest finite reflectivity per 1 km range bin in each ray."""
    volume = Level2File(io.BytesIO(raw), has_volume_header=False)
    rays = []
    for sweep in volume.sweeps:
        for header, *_, moments in sweep:
            if b"REF" not in moments:
                continue
            info, samples = moments[b"REF"]
            # Zero encodes no measured value. Codes 1..101 span -30..70 dBZ.
            distances = info.first_gate + np.arange(len(samples)) * info.gate_width
            valid = np.isfinite(samples) & (distances >= 0) & (distances < RANGE_KM)
            bins = np.zeros(RANGE_KM, dtype=np.uint8)
            codes = np.clip(np.rint(samples[valid]) + 31, 1, 101).astype(np.uint8)
            np.maximum.at(bins, distances[valid].astype(int), codes)
            rays.append(
                [
                    round(header.az_angle, 2),
                    header.az_spacing,
                    header.el_num,
                    round(header.el_angle, 2),
                    base64.b64encode(bins).decode("ascii"),
                    header.time_ms,  # UTC milliseconds since midnight, from the radar.
                ]
            )
    return rays
