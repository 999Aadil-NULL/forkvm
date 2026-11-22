from unittest import TestCase

from more_itertools import chunked


class ChunkedStrictIssueTests(TestCase):
    def test_short_chunk_not_yielded(self):
        seen = []
        with self.assertRaises(ValueError):
            for c in chunked([1, 2, 3, 4, 5], 2, strict=True):
                seen.append(c)
        self.assertEqual(seen, [[1, 2], [3, 4]])

    def test_divisible_ok(self):
        self.assertEqual(list(chunked([1, 2, 3, 4], 2, strict=True)), [[1, 2], [3, 4]])
