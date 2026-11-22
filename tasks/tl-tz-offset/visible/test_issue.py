import datetime
import unittest

import tomli


class TzOffsetIssue(unittest.TestCase):
    def test_negative_with_minutes(self):
        t = tomli.loads("t = 2021-01-01T00:00:00-03:30")["t"]
        self.assertEqual(t.utcoffset(), -datetime.timedelta(hours=3, minutes=30))

    def test_positive_with_minutes(self):
        t = tomli.loads("t = 2021-01-01T00:00:00+05:30")["t"]
        self.assertEqual(t.utcoffset(), datetime.timedelta(hours=5, minutes=30))
