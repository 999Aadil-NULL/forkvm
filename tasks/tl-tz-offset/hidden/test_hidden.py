import datetime
import unittest

import tomli


class TzOffsetHidden(unittest.TestCase):
    def test_all_offsets(self):
        for sign in "+-":
            for h in (0, 1, 5, 11, 23):
                for m in (0, 1, 30, 45, 59):
                    doc = f"t = 1999-12-31T23:59:59.5{sign}{h:02d}:{m:02d}"
                    with self.subTest(doc=doc):
                        t = tomli.loads(doc)["t"]
                        want = datetime.timedelta(hours=h, minutes=m) * (1 if sign == "+" else -1)
                        self.assertEqual(t.utcoffset(), want)
                        self.assertEqual(t.microsecond, 500000)

    def test_zulu_and_local(self):
        self.assertEqual(tomli.loads("t = 2000-01-01T00:00:00Z")["t"].utcoffset(), datetime.timedelta(0))
        self.assertIsNone(tomli.loads("t = 2000-01-01T00:00:00")["t"].tzinfo)
