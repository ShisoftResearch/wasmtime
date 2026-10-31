import pathlib
import tarfile
import tempfile
import unittest

from package import create_archive


class PackageTests(unittest.TestCase):
    def test_archive_is_repeatable_and_excludes_local_state(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            (root / "src").mkdir()
            (root / "src/main.rs").write_text("fn main() {}\n")
            (root / "target").mkdir()
            (root / "target/cache").write_text("not distributable")
            (root / "Cargo.lock").write_text(
                'version = 4\n\n[[patch.unused]]\nname = "parent-only-patch"\n'
            )
            destination = root / "dist/package.tar.gz"
            create_archive(root, destination)
            first = destination.read_bytes()
            create_archive(root, destination)
            self.assertEqual(first, destination.read_bytes())
            with tarfile.open(destination) as archive:
                names = archive.getnames()
                self.assertIn("transactional-kotlin/src/main.rs", names)
                self.assertFalse(any("target/" in name or "dist/" in name for name in names))
                self.assertEqual(
                    archive.extractfile("transactional-kotlin/Cargo.lock").read(), b"version = 4\n"
                )

    def test_symlinks_are_not_followed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            (root / "external").symlink_to("/etc/passwd")
            destination = root / "dist/package.tar.gz"
            create_archive(root, destination)
            with tarfile.open(destination) as archive:
                self.assertEqual(archive.getnames(), [])


if __name__ == "__main__":
    unittest.main()
