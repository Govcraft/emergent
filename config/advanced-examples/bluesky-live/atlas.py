# /// script
# requires-python = ">=3.12,<3.14"
# dependencies = [
#   "emergent-client==0.16.0", "numpy==2.5.5", "tokenizers==0.23.3",
#   "safetensors==0.8.0", "huggingface-hub==2.7.0",
# ]
# ///
"""Compute a shared map of active posts, using local multilingual embeddings."""

import asyncio
import hashlib
import math
import os
import re
import sys
from collections import defaultdict, deque
from dataclasses import dataclass, field

os.environ["OPENBLAS_NUM_THREADS"] = "1"
os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
os.environ["HF_HUB_DISABLE_XET"] = "1"

import numpy as np
from emergent import EmergentHandler, create_message
from huggingface_hub import hf_hub_download
from safetensors import safe_open
from tokenizers import Tokenizer

MODEL = "minishlab/potion-multilingual-128M"
REVISION = "73908c3438cf03b6a01bcb9611d62b23d0726f08"
# Fixed landmarks keep the map comparable across sessions. Each quartet
# defines two contrasting axes within its topic, west/east and north/south.
TOPICS = {
    "Space & science": (
        "astronomy planets galaxy stars",
        "physics research science discovery",
        "NASA rocket satellite moon",
        "biology medicine health research",
    ),
    "Technology": (
        "software developer coding computers",
        "AI machine learning robotics",
        "internet networks cybersecurity",
        "phones gadgets hardware chips",
    ),
    "World affairs": (
        "president government elections democracy",
        "war conflict peace foreign policy",
        "politics congress court laws",
        "news society rights protests",
    ),
    "Business": (
        "stock market investing finance",
        "small business company sales",
        "economy trade inflation jobs",
        "money banking crypto bitcoin",
    ),
    "Nature": (
        "forest flowers plants garden",
        "ocean wildlife birds animals",
        "climate environment weather storm",
        "mountains sunset landscape nature",
    ),
    "Daily life": (
        "friends family relationships love",
        "school college work job life",
        "morning happy today weekend",
        "home tired sleep feelings",
    ),
    "Art & books": (
        "drawing fanart painting illustration",
        "books reading novel literature",
        "artists design comics manga",
        "writing poetry stories authors",
    ),
    "Music": (
        "concert festival live band",
        "song album music playlist",
        "guitar drums rock metal",
        "singing pop dance hiphop",
    ),
    "Travel & food": (
        "travel vacation trip city",
        "food dinner lunch restaurant",
        "hotel airplane train tourism",
        "cooking recipes coffee baking",
    ),
    "Sports": (
        "soccer football match goal",
        "baseball basketball team championship",
        "sports league tournament players",
        "racing fitness training running",
    ),
    "Games": (
        "video games gaming console xbox",
        "board games cards tabletop",
        "playstation nintendo steam games",
        "rpg gamer esports streaming",
    ),
    "Film & TV": (
        "cinema movie actors film",
        "television series episode show",
        "anime animation cartoons",
        "watching netflix tv drama",
    ),
}
CENTERS = {
    name: (
        round((i % 4 + 0.48 + 0.15 * (i // 4 % 2)) / 4, 3),
        round((i // 4 + 0.5) / 3, 3),
    )
    for i, name in enumerate(TOPICS)
}
TOPICS_IN = [
    "jet.frame",
    "sky.activity",
    "sky.breakout",
    "sky.preview",
    "sky.tally",
    "sky.totals",
]


def model_file(name):
    return hf_hub_download(MODEL, name, revision=REVISION)


class Semantics:
    def __init__(self):
        self.tokenizer = Tokenizer.from_file(model_file("tokenizer.json"))
        self.tokenizer.enable_truncation(max_length=128)
        with safe_open(model_file("model.safetensors"), framework="numpy") as f:
            self.weights = f.get_tensor("embeddings")
        self.landmarks = np.stack(
            [self.vector(text) for group in TOPICS.values() for text in group]
        )
        # A shared linear projection spreads near neighbours without per-post noise.
        self.axes = (
            np.random.default_rng(27)
            .standard_normal((2, self.weights.shape[1]))
            .astype(np.float32)
        )

    def vector(self, text):
        cleaned = re.sub(r"https?://\S+|@[\w.-]+", "", text[:1500]).strip()
        if not any(c.isalnum() for c in cleaned):
            return None
        tokens = self.tokenizer.encode(cleaned, add_special_tokens=False).ids
        if not tokens:
            return None
        vec = self.weights[tokens].mean(axis=0)
        norm = np.linalg.norm(vec)
        return vec / norm if norm > 0 else None

    def locate(self, vec):
        scores = (self.landmarks @ vec).reshape(-1, 4)
        best = int(np.argmax(0.6 * scores.max(axis=1) + 0.4 * scores.mean(axis=1)))
        local = scores[best]
        if local.max() < 0.23:
            return None
        topic = list(TOPICS)[best]
        x, y = CENTERS[topic]
        offset = np.tanh((local[1::2] - local[::2]) * 2.6 + 0.47 * (self.axes @ vec))
        return topic, x + 0.104 * float(offset[0]), y + 0.127 * float(offset[1])


@dataclass
class Star:
    last: int
    x: float
    y: float
    topic: str = ""
    vec: np.ndarray | None = None
    observed: int = 0
    total: int | None = None
    version: tuple = (0, 0)
    burst: int = 0
    times: deque = field(default_factory=deque)
    sent: tuple = ()
    sent_at: int = 0

    def appearance(self, now):
        while self.times and self.times[0] <= now - 10000:
            self.times.popleft()
        recent = sum(t > now - 5000 for t in self.times)
        delta = 2 * recent - len(self.times)
        # A bounded log scale lets a viral post and a small one coexist.
        count = self.total if self.total is not None else self.observed
        size = round(min(1, math.log1p(count) / math.log(10001)), 3)
        light = round(0.29 + 0.71 * (1 - math.exp(-recent / 3)), 3)
        color = "rising" if delta > 0 else "cooling" if delta < 0 else "steady"
        return size, light, color


class Atlas:
    def __init__(self, semantics):
        self.model = semantics
        self.stars = {}
        self.painted = 0
        # Keep reusable placements for older posts without keeping their text.
        self.placements = {}

    def star(self, key, at):
        if key not in self.stars:
            # Textless targets stay in an unclassified background layer.
            self.stars[key] = Star(
                at, int(key[:8], 16) / 2**32, int(key[8:], 16) / 2**32
            )
            if key in self.placements:
                s = self.stars[key]
                s.vec, s.topic, s.x, s.y = self.placements[key]
        s = self.stars[key]
        s.last = max(s.last, at)
        return s

    def describe(self, key, text, at):
        s = self.star(key, at)
        if s.vec is not None:
            return
        s.vec = self.model.vector(text)
        if s.vec is not None:
            point = self.model.locate(s.vec)
            if point:
                s.topic, s.x, s.y = point
                self.placements[key] = (s.vec, *point)
                if len(self.placements) > 32000:
                    self.placements.pop(next(iter(self.placements)))

    def posts(self, frames, at):
        for frame in frames:
            commit = frame.get("commit") or {}
            if (
                commit.get("collection") != "app.bsky.feed.post"
                or commit.get("operation") != "create"
            ):
                continue
            record = commit.get("record") or {}
            if (
                not isinstance(record, dict)
                or not frame.get("did")
                or not commit.get("rkey")
                or record.get("labels")
            ):
                continue
            text = record.get("text")
            if isinstance(text, str) and text:
                uri = f"at://{frame['did']}/app.bsky.feed.post/{commit['rkey']}"
                self.describe(hashlib.sha256(uri.encode()).hexdigest()[:16], text, at)

    def enrich(self, event, at):
        for update in event.get("updates", (event,)):
            self.enrich_star(update, at)

    def enrich_star(self, event, at):
        key = event.get("star")
        if not key:
            return
        s = self.star(key, at)
        if "during" in event:
            s.burst = event["at"]
        text = (event.get("post") or {}).get("text")
        if text:
            self.describe(key, text, at)
        totals = event.get("totals")
        if totals:
            version = (totals["asOf"], totals.get("revision", 0))
            counts = [totals[k] for k in ("like", "reply", "repost")]
            if version > s.version and None not in counts:
                s.version = version
                s.total = sum(counts)

    def activity(self, lights, at):
        for kind, key in lights:
            s = self.star(key, at)
            if kind != "post":
                s.observed += 1
                s.times.append(at)

    def attraction(self, now):
        # Only compare mapped stars against recent breakouts in their galaxy.
        pulls = {}
        groups = defaultdict(list)
        for key, s in self.stars.items():
            if s.topic:
                groups[s.topic].append((key, s))
        for group in groups.values():
            anchors = [(k, s) for k, s in group if s.burst and now - s.burst < 20000]
            if not anchors:
                continue
            neighbours = [
                (k, s) for k, s in group if not s.burst or now - s.burst >= 20000
            ]
            if not neighbours:
                continue
            scores = (
                np.stack([s.vec for _, s in neighbours])
                @ np.stack([s.vec for _, s in anchors]).T
            )
            weights = np.array(
                [min(1, (20000 - now + s.burst) / 6000) for _, s in anchors]
            )
            forces = np.clip((scores - 0.32) * 1.6, 0, 0.72) * weights
            for i, j in enumerate(forces.argmax(axis=1)):
                strength = float(forces[i, j])
                if strength < 0.05:
                    continue
                key, s = neighbours[i]
                parent, anchor = anchors[j]
                pulls[key] = (
                    s.x + (anchor.x - s.x) * strength,
                    s.y + (anchor.y - s.y) * strength,
                    parent,
                )
        return pulls

    def render(self, now):
        if now - self.painted < 300:
            return
        self.painted = now
        self.stars = {k: s for k, s in self.stars.items() if now - s.last < 23000}
        if len(self.stars) > 12000:
            self.stars = dict(
                sorted(self.stars.items(), key=lambda item: item[1].last)[-12000:]
            )
        pulls = self.attraction(now)
        changes = []
        for key, s in self.stars.items():
            x, y, parent = pulls.get(key, (s.x, s.y, None))
            state = (round(x, 4), round(y, 4), s.topic, *s.appearance(now), parent)
            # A new viewer replays 24 seconds. Refresh unchanged placements
            # before they age out of that history.
            if state == s.sent and now - s.sent_at < 18000:
                continue
            s.sent = state
            s.sent_at = now
            changes.append((key, *state, s.last))
        if changes:
            return {"at": now, "centers": CENTERS, "stars": changes}


async def main():
    atlas = Atlas(Semantics())
    async with (
        await EmergentHandler.connect(os.environ["EMERGENT_NAME"]) as handler,
        await handler.subscribe(TOPICS_IN) as messages,
    ):
        async for msg in messages:
            event = msg.payload or {}
            at = msg.timestamp_ms
            if msg.message_type == "jet.frame":
                atlas.posts(event.get("frames", []), at)
            elif msg.message_type == "sky.activity":
                if (msg.metadata or {}).get("stream") != "chunk":
                    continue
                atlas.activity(event["lights"], at)
                changes = atlas.render(at)
                if changes:
                    await handler.publish_ack(
                        create_message("sky.map").caused_by(msg.id).payload(changes)
                    )
            else:
                atlas.enrich(event, at)


if __name__ == "__main__":
    if "--test" in sys.argv:
        import unittest

        sys.dont_write_bytecode = True
        unittest.main(module="atlas_test", argv=[sys.argv[0]])
    elif "--prepare" in sys.argv:
        Semantics()
        print("Local model ready")
    else:
        asyncio.run(main())
