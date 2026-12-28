import io
import json
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

from check_release import manifest


VERSION = "0.1.0-local"
TITLE = "PPSA99999"  # Synthetic archive fixture.
LAUNCHER = '{"format":1}'


class ReleaseArchives(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.directory = Path(scratch.name)
        with zipfile.ZipFile(self.file("Windows-x64.zip"), "w") as archive:
            archive.writestr("MechanizedRecomp.exe", b"MZfixture")
            archive.writestr("recomplauncher.json", LAUNCHER)
            archive.writestr("LICENSE.txt", "Licence")
            archive.writestr("THIRD-PARTY-NOTICES.txt", "Notices")
        with tarfile.open(self.file("Linux-x64.tar.gz"), "w:gz") as archive:
            for name, data, mode in [
                ("MechanizedRecomp", b"\x7fELFfixture", 0o755),
                ("recomplauncher.json", LAUNCHER.encode(), 0o644),
                ("LICENSE.txt", b"Licence", 0o644),
                ("THIRD-PARTY-NOTICES.txt", b"Notices", 0o644),
            ]:
                member = tarfile.TarInfo(name)
                member.size, member.mode = len(data), mode
                archive.addfile(member, io.BytesIO(data))

        # A header whose empty table of sections ends with it.
        header = bytearray(64)
        header[:4], header[8:11], header[40], header[58] = b"\x7fELF", b"AI\x02", 64, 64
        self.file("Linux-x64.AppImage").write_bytes(bytes(header) + b"hsqsfixture")

    def file(self, suffix):
        return self.directory / f"MechanizedRecomp-v{VERSION}-{suffix}"

    def ps5(self, title=TITLE, extra=None):
        with zipfile.ZipFile(self.file("PS5.zip"), "w") as archive:
            archive.writestr(f"{TITLE}/eboot.bin", b"fixture")
            archive.writestr(f"{TITLE}/sce_sys/param.json", json.dumps({"titleId": title}))
            archive.writestr(f"{TITLE}/LICENSE.txt", "Licence")
            archive.writestr(f"{TITLE}/THIRD-PARTY-NOTICES.txt", "Notices")
            if extra:
                archive.writestr(extra, b"fixture")

    def test_requires_the_ps5_archive_by_default(self):
        with self.assertRaisesRegex(ValueError, "PS5.zip"):
            manifest(self.directory, VERSION)
        self.assertEqual(len(manifest(self.directory, VERSION, desktop_only=True).splitlines()), 3)
        self.ps5()
        self.assertEqual(len(manifest(self.directory, VERSION).splitlines()), 4)

    def test_appimage_needs_its_file_system(self):
        path = self.file("Linux-x64.AppImage")
        path.write_bytes(path.read_bytes()[:64])
        with self.assertRaisesRegex(ValueError, "no file system"):
            manifest(self.directory, VERSION, desktop_only=True)

    def test_ps5_title_matches_its_folder(self):
        self.ps5(title="PPSA90001")
        with self.assertRaisesRegex(ValueError, "title ID and folder differ"):
            manifest(self.directory, VERSION)

    def test_ps5_archive_rejects_player_data_and_unsafe_paths(self):
        for path, error in [
            (f"{TITLE}/disc.iso", "game input"),
            (f"{TITLE}/libsre.prx", "game input"),
            (f"{TITLE}/Data/.cache/program.bin", "game input"),
            (f"{TITLE}/../outside.txt", "unsafe archive path"),
        ]:
            with self.subTest(path=path):
                self.ps5(extra=path)
                with self.assertRaisesRegex(ValueError, error):
                    manifest(self.directory, VERSION)
