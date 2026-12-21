import io
import tempfile
import unittest
import zipfile
from pathlib import Path

from PIL import Image

from eval.labpbr_pack_calibrate import calibrate_pack, scale_alpha_map


class LabPbrPackCalibrateTest(unittest.TestCase):
    def test_alpha_sentinels_and_rounding(self) -> None:
        lut = scale_alpha_map(1.0 / 32.0)
        self.assertEqual(lut[0], 0)
        self.assertEqual(lut[255], 255)
        self.assertEqual(lut[254], 8)
        self.assertEqual(lut[16], 1)   # 0.5 rounds up
        self.assertEqual(lut[15], 0)
        self.assertEqual(lut[128], 4)

    def test_rewrites_only_specular_alpha_in_a_copy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            src = tmp_path / "in.zip"
            dst = tmp_path / "out.zip"
            alphas = [0, 1, 16, 32, 64, 128, 254, 255]
            im = Image.new("RGBA", (len(alphas), 1))
            for x, a in enumerate(alphas):
                im.putpixel((x, 0), (10 + x, 20 + x, 30 + x, a))
            buf = io.BytesIO()
            im.save(buf, format="PNG")
            with zipfile.ZipFile(src, "w") as z:
                z.writestr("assets/demo/textures/block/stone_s.png", buf.getvalue())
                z.writestr("pack.mcmeta", b'{"pack":{"format":34}}')
                z.writestr("assets/demo/textures/block/stone.png", b"not a specular png")
            before = src.read_bytes()
            report = calibrate_pack(src, dst, 1.0 / 32.0)
            self.assertEqual(src.read_bytes(), before)
            self.assertEqual(report["specularPngs"], 1)
            self.assertEqual(report["entries"], 3)
            self.assertEqual(report["sentinel255Preserved"], 1)
            self.assertEqual(report["alphaZeroPreserved"], 1)
            with zipfile.ZipFile(dst) as z:
                self.assertEqual(z.read("pack.mcmeta"), b'{"pack":{"format":34}}')
                self.assertEqual(z.read("assets/demo/textures/block/stone.png"), b"not a specular png")
                out = Image.open(io.BytesIO(z.read("assets/demo/textures/block/stone_s.png")))
                self.assertEqual(out.mode, "RGBA")
                self.assertEqual([out.getpixel((x, 0))[3] for x in range(len(alphas))],
                                 [0, 0, 1, 1, 2, 4, 8, 255])
                self.assertEqual(out.getpixel((3, 0))[:3], (13, 23, 33))

    def test_refuses_to_overwrite_input(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "in.zip"
            with zipfile.ZipFile(src, "w") as z:
                z.writestr("x.txt", b"x")
            with self.assertRaises(ValueError):
                calibrate_pack(src, src, 0.5)
            with self.assertRaises(ValueError):
                scale_alpha_map(1.5)

    def test_relocate_moves_only_sidecars_to_safe_tree(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "in.zip"
            dst = Path(tmp) / "out.zip"
            with zipfile.ZipFile(src, "w") as z:
                z.writestr("assets/minecraft/textures/block/stone.png", b"base")
                sidecar = io.BytesIO()
                Image.new("RGBA", (2, 2), (128, 128, 255, 16)).save(sidecar, format="PNG")
                z.writestr("assets/minecraft/textures/block/stone_s.png", sidecar.getvalue())
                z.writestr("assets/minecraft/textures/block/stone_n.png", sidecar.getvalue())
                z.writestr("pack.mcmeta", b"{}")
            report = calibrate_pack(src, dst, 1.0, relocate=True)
            self.assertEqual(report["relocatedSidecars"], 2)
            with zipfile.ZipFile(dst) as z:
                names = set(z.namelist())
                self.assertIn("assets/minecraft/textures/block/stone.png", names)
                self.assertIn("assets/minecraft/textures/labpbr/block/stone_s.png", names)
                self.assertIn("assets/minecraft/textures/labpbr/block/stone_n.png", names)
                self.assertNotIn("assets/minecraft/textures/block/stone_s.png", names)
                self.assertNotIn("assets/minecraft/textures/block/stone_n.png", names)


if __name__ == "__main__":
    unittest.main()
