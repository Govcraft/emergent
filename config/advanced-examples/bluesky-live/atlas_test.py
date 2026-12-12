"""Exercise the actual local embedding model and the stream-to-map contract."""

import hashlib
import json
import math
import unittest

from atlas import Atlas, Semantics


class AtlasTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.model = Semantics()

    def setUp(self):
        self.atlas = Atlas(self.model)

    def test_topics_and_semantic_distance(self):
        def locate(text):
            return self.model.locate(self.model.vector(text))

        soccer = locate("soccer team scored a goal in the football match")
        goal = locate("a goal in the soccer match")
        music = locate("concert live band singing a new album")
        self.assertEqual(soccer[0], "Sports")
        self.assertEqual(goal[0], "Sports")
        self.assertEqual(music[0], "Music")
        self.assertLess(
            math.dist(soccer[1:], goal[1:]), math.dist(soccer[1:], music[1:])
        )
        self.assertEqual(locate("足球選手")[0], "Sports")
        self.assertIsNone(self.model.vector("https://example.com 👋"))

    def test_size_light_and_momentum_use_different_time_scales(self):
        a = self.atlas
        key = "0123456789abcdef"
        a.activity([["post", key]], 1000)
        baseline = a.stars[key].appearance(1000)
        a.activity([["like", key], ["reply", key], ["repost", key]], 1100)
        s = a.stars[key]
        size, light, color = s.appearance(1100)
        self.assertGreater(size, baseline[0])
        self.assertGreater(light, baseline[1])
        self.assertEqual(color, "rising")
        self.assertEqual(s.appearance(6100), (size, baseline[1], "cooling"))
        self.assertEqual(s.appearance(11100), (size, baseline[1], "steady"))
        a.enrich(
            {
                "star": key,
                "totals": {"asOf": 1400, "like": 55, "reply": 2, "repost": 4},
            },
            1500,
        )
        a.enrich(
            {"star": key, "totals": {"asOf": 1300, "like": 5, "reply": 0, "repost": 0}},
            1600,
        )
        self.assertEqual(s.total, 61)
        self.assertGreater(s.appearance(11100)[0], size)

    def test_tally_batch_applies_every_star_and_ignores_stale_revisions(self):
        a = self.atlas
        base = {"asOf": 1000, "like": 10, "reply": 1, "repost": 0}
        keys = ["a" * 16, "b" * 16, "c" * 16]
        a.enrich({"star": keys[0], "totals": {**base, "revision": 2, "like": 20}}, 1300)
        updates = [{"star": k, "totals": {**base, "revision": 1}} for k in keys]
        a.enrich({"updates": updates}, 1400)
        self.assertEqual([a.stars[k].total for k in keys], [21, 11, 11])

    def test_gravity_pulls_related_posts_then_releases_them(self):
        a = self.atlas
        one, two, other = "a" * 16, "b" * 16, "c" * 16
        a.describe(one, "football match team goal", 1000)
        a.describe(two, "soccer match team goal", 1000)
        a.describe(other, "rock music band concert", 1000)
        self.assertEqual(a.attraction(1000), {})
        a.enrich({"star": one, "during": 7, "at": 1500}, 1500)
        pulls = a.attraction(2500)
        self.assertEqual(set(pulls), {two})
        x, y, parent = pulls[two]
        self.assertEqual(parent, one)
        s = a.stars[two]
        anchor = a.stars[one]
        self.assertLess(
            math.dist((x, y), (anchor.x, anchor.y)),
            math.dist((s.x, s.y), (anchor.x, anchor.y)),
        )
        self.assertEqual(a.attraction(21500), {})

    def test_deltas_do_not_disclose_text_or_identities_and_expired_posts_can_return(
        self,
    ):
        a = self.atlas
        did = "did:plc:abc"
        uri = "at://" + did + "/app.bsky.feed.post/id"
        key = hashlib.sha256(uri.encode()).hexdigest()[:16]
        text = "astronomy planets galaxy stars"
        a.posts(
            [
                {
                    "did": did,
                    "commit": {
                        "operation": "create",
                        "collection": "app.bsky.feed.post",
                        "rkey": "id",
                        "record": {"text": text},
                    },
                }
            ],
            1000,
        )
        msg = a.render(1000)
        self.assertEqual(msg["stars"][0][0], key)
        self.assertEqual(msg["stars"][0][3], "Space & science")
        self.assertNotIn(text, json.dumps(msg))
        self.assertNotIn(did, json.dumps(msg))
        self.assertIsNone(a.render(1500))
        self.assertEqual(a.render(19000)["stars"], msg["stars"])
        a.render(24000)
        self.assertFalse(a.stars)
        a.activity([["like", key]], 25000)
        self.assertEqual(a.stars[key].topic, "Space & science")

    def test_unknown_posts_can_gain_context_from_a_preview(self):
        a = self.atlas
        key = "a" * 16
        a.activity([["repost", key]], 1000)
        self.assertEqual(a.render(1000)["stars"][0][3], "")
        a.enrich({"star": key, "post": {"text": "guitar rock music album"}}, 1300)
        self.assertEqual(a.render(1400)["stars"][0][3], "Music")
