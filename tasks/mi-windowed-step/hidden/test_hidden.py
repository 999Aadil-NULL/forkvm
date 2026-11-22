from unittest import TestCase

from more_itertools import windowed

_PAD = object()


def reference(seq, n, step):
    seq = list(seq)
    if not seq:
        return []
    out = []
    i = 0
    while i < len(seq):
        w = seq[i : i + n]
        out.append(tuple(w) + (_PAD,) * (n - len(w)))
        if i + n >= len(seq):
            break
        i += step
    return out


class WindowedHidden(TestCase):
    def test_against_reference(self):
        for n in range(1, 6):
            for step in range(1, 8):
                for length in range(0, 15):
                    with self.subTest(n=n, step=step, length=length):
                        got = list(windowed(range(length), n, fillvalue=_PAD, step=step))
                        self.assertEqual(got, reference(range(length), n, step))
