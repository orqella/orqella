import tempfile
import unittest
from pathlib import Path

from review import client_pins, digest, inventory


class ReviewTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.file = self.root / "payload"
        self.file.write_bytes(b"fixture")
        self.manifest = self.root / "SHA256SUMS"
        self.line = digest(self.file) + "  payload\n"
        self.manifest.write_text(self.line)
        inventory(self.root, {"payload"})

    def test_bad_manifest(self):
        for text in ["", self.line * 2, self.line.replace("payload", "../payload"),
                     self.line.rstrip(), self.line + "another file\n"]:
            self.manifest.write_text(text)
            with self.assertRaises(ValueError):
                inventory(self.root, {"payload"})

    def test_changed_file(self):
        self.file.write_bytes(b"changed")
        with self.assertRaises(ValueError):
            inventory(self.root, {"payload"})

    def test_receipt_requires_exact_client_commits(self):
        valid = '{"mobile":"' + "a" * 40 + '","website":"' + "b" * 40 + '"}'
        self.assertEqual(client_pins(valid), {"mobile": "a" * 40, "website": "b" * 40})
        for raw in ["{}", "[]", valid.replace("website", "other"), valid.replace("a" * 40, "main"),
                    valid.replace("b" * 40, "b" * 39), valid.replace('"' + "b" * 40 + '"', "null")]:
            with self.assertRaisesRegex(ValueError, "client pins"):
                client_pins(raw)

    def test_extra_file_even_if_listed(self):
        (self.root / "token").write_bytes(b"fixture")
        for extra in ["", self.line.replace("payload", "token")]:
            self.manifest.write_text(self.line + extra)
            with self.assertRaises(ValueError):
                inventory(self.root, {"payload"})

    def test_link_with_same_bytes(self):
        self.file.rename(self.root / "original")
        self.file.symlink_to("original")
        with self.assertRaisesRegex(ValueError, "link"):
            inventory(self.root, {"payload"})


if __name__ == "__main__":
    unittest.main()
