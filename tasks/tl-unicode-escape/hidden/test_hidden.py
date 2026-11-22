import unittest

import tomli


class UnicodeEscapeHidden(unittest.TestCase):
    def test_escapes_in_all_basic_string_kinds(self):
        cases = {
            's = "\\U0001F600"': "\U0001f600",
            's = "a\\U00000041b"': "aAb",
            's = "\\u0041\\U00000042\\u0043"': "ABC",
            's = """\\U0001F600\nx"""': "\U0001f600\nx",
            'k."\\U00000041" = 1': None,
        }
        for doc, want in cases.items():
            with self.subTest(doc=doc):
                got = tomli.loads(doc)
                if want is None:
                    self.assertEqual(got, {"k": {"A": 1}})
                else:
                    self.assertEqual(got, {"s": want})

    def test_invalid_escapes_still_rejected(self):
        for doc in ['s = "\\U0001F60"', 's = "\\U0011FFFF"', 's = "\\u12"', 's = "\\UD800DC00"']:
            with self.subTest(doc=doc), self.assertRaises(tomli.TOMLDecodeError):
                tomli.loads(doc)
