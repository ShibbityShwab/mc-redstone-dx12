"""Unit tests for scripts/labpbr_test_pack.py (stdlib unittest + Pillow).

Run from the repository root:
    python -m unittest discover -s scripts/tests -p "test_labpbr_test_pack.py" -v

All install/uninstall tests use disposable temp directories; no real Prism
instance, options.txt, world save, or GPU/client process is touched.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import labpbr_test_pack as tool  # noqa: E402  (path set up above)


def make_base_png(seed: int, width: int = 16, height: int = 16, mode: str = "RGBA") -> bytes:
    """Deterministic, non-uniform base texture bytes (never a valid sidecar)."""
    channels = len(mode)
    base = (
        (seed * 53 + 17) % 256,
        (seed * 97 + 41) % 256,
        (seed * 29 + 7) % 256,
        (200 + seed * 11) % 256,
    )
    image = Image.new(mode, (width, height))
    pixels = image.load()
    for y in range(height):
        for x in range(width):
            pixels[x, y] = (
                (base[0] + x * 11 + y * 3) % 256,
                (base[1] + x * 5 + y * 13) % 256,
                (base[2] + x * 7 + y * 17) % 256,
                (base[3] + x * 3 + y * 5) % 256,
            )[:channels]
    buffer = io.BytesIO()
    image.save(buffer, format="PNG", optimize=True)
    return buffer.getvalue()


def write_tiny_jar(path: Path, blocks: dict[str, tuple[int, int, str]]) -> dict[str, bytes]:
    """Write a fake client jar with the given top-level block PNGs and decoy entries."""
    path.parent.mkdir(parents=True, exist_ok=True)
    payload: dict[str, bytes] = {}
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
        for seed, (name, (width, height, mode)) in enumerate(blocks.items(), start=1):
            data = make_base_png(seed, width, height, mode)
            zf.writestr(f"{tool.BLOCK_PREFIX}{name}.png", data)
            payload[name] = data
        # Decoys that must be ignored by load_block_sources:
        zf.writestr("assets/minecraft/textures/item/apple.png", make_base_png(90))
        zf.writestr(f"{tool.BLOCK_PREFIX}nested/thing.png", make_base_png(91))
        zf.writestr(f"{tool.BLOCK_PREFIX}readme.txt", "not a png")
        zf.writestr("pack.mcmeta", "{}")
        zf.writestr(f"{tool.BLOCK_PREFIX}", b"")
    return payload


def load_zip_image(zip_path: Path, member: str) -> Image.Image:
    with zipfile.ZipFile(zip_path) as zf:
        data = zf.read(member)
    with Image.open(io.BytesIO(data)) as image:
        image.load()
        return image.copy()


def rgba_pixels(image: Image.Image) -> list[tuple[int, int, int, int]]:
    """All RGBA pixels without Image.getdata(), which Pillow 13 deprecates."""
    raw = image.tobytes()
    return [tuple(raw[i : i + 4]) for i in range(0, len(raw), 4)]  # type: ignore[misc]


def make_meta_zip(path: Path, meta_text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("pack.mcmeta", meta_text)
        zf.writestr(f"{tool.BLOCK_PREFIX}stone.png", make_base_png(1))


class LabpbrTestPackTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="labpbr-test-pack-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.jar = self.tmp / "tiny-client.jar"
        self.payload = write_tiny_jar(
            self.jar,
            {
                "stone": (16, 16, "RGBA"),
                "oak_planks": (16, 16, "RGB"),
                "dirt": (16, 32, "RGBA"),
            },
        )

    # -- helpers ---------------------------------------------------------

    def run_cli(self, *argv: object) -> tuple[int, str, str]:
        out = io.StringIO()
        err = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = tool.main([str(a) for a in argv])
        return code, out.getvalue(), err.getvalue()

    def build(self, mode: str = "mild", name: str | None = None, jar: Path | None = None) -> Path:
        out = self.tmp / (name or f"{mode}.zip")
        tool.build_pack(mode, jar or self.jar, out)
        return out

    def make_instance(self, root_name: str = "inst", sub: str = "minecraft") -> tuple[Path, Path]:
        instance = self.tmp / root_name
        mc = instance / sub
        mc.mkdir(parents=True, exist_ok=True)
        return instance, mc

    # -- metadata / layout ----------------------------------------------

    def test_metadata_layout_verbatim_bases_and_deterministic_zip(self) -> None:
        out = self.tmp / "build-a" / tool.PACK_FILE_NAME
        result = tool.build_pack("mild", self.jar, out)

        self.assertEqual(result.mode, "mild")
        self.assertEqual(result.jar_block_pngs, 3)
        self.assertEqual(result.textures, 3)
        self.assertEqual(result.skipped_textures, 0)
        self.assertEqual(result.sidecar_images, 6)
        self.assertEqual(result.zip_entries, 1 + 3 * 3)
        self.assertEqual(result.zip_bytes, out.stat().st_size)

        expected_names = {"pack.mcmeta"}
        for name in self.payload:
            expected_names.update(
                {
                    f"{tool.BLOCK_PREFIX}{name}.png",
                    f"{tool.BLOCK_PREFIX}{name}_s.png",
                    f"{tool.BLOCK_PREFIX}{name}_n.png",
                }
            )
        with zipfile.ZipFile(out) as zf:
            self.assertIsNone(zf.testzip())
            self.assertEqual(set(zf.namelist()), expected_names)
            self.assertEqual(len(zf.namelist()), len(expected_names))
            meta = json.loads(zf.read("pack.mcmeta").decode("utf-8"))
            pack = meta["pack"]
            self.assertEqual(pack["pack_format"], 104)
            self.assertEqual(pack["min_format"], [104, 0])
            self.assertEqual(pack["max_format"], [104, 0])
            self.assertIn("mild", pack["description"])
            self.assertIn("synthetic", pack["description"].lower())
            for name, base_bytes in self.payload.items():
                self.assertEqual(zf.read(f"{tool.BLOCK_PREFIX}{name}.png"), base_bytes)
            # No decoy entry leaked into the pack.
            self.assertNotIn("assets/minecraft/textures/item/apple.png", zf.namelist())
            self.assertNotIn(f"{tool.BLOCK_PREFIX}nested/thing.png", zf.namelist())

        # Fixed zip timestamps and deterministic sidecar encoding make rebuilding byte-identical.
        out2 = self.tmp / "build-b" / tool.PACK_FILE_NAME
        tool.build_pack("mild", self.jar, out2)
        self.assertEqual(out.read_bytes(), out2.read_bytes())

    def test_pack_constants_and_default_paths(self) -> None:
        self.assertEqual(tool.PACK_FORMAT, 104)
        self.assertEqual(tool.MIN_FORMAT, [104, 0])
        self.assertEqual(tool.MAX_FORMAT, [104, 0])
        self.assertEqual(tool.PACK_FILE_NAME, "LabPBRTest.zip")
        self.assertEqual(tool.PACK_ENTRY, "file/LabPBRTest.zip")
        self.assertEqual(tool.BACKUP_FILE_NAME, "options.txt.pre-labpbr-test")
        self.assertEqual(tool.default_output_dir(), tool.REPO_ROOT / "temp" / "test-packs")
        self.assertEqual(tool.default_pack_path(), tool.default_output_dir() / "LabPBRTest.zip")
        self.assertEqual(tool.MODES, ("mild", "metallic", "emissive", "realistic"))

    # -- sidecar values -------------------------------------------------

    def test_fixed_modes_sidecar_values_and_alpha(self) -> None:
        cases = (
            ("mild", (120, 128, 0, 0), 24),
            ("metallic", (230, 245, 0, 0), 72),
            ("emissive", (120, 128, 0, 100), 24),
        )
        for mode, expected_s, amplitude in cases:
            with self.subTest(mode=mode):
                self.assertEqual(tool.NORMAL_AMPLITUDE[mode], amplitude)
                out = self.build(mode)
                for name in self.payload:
                    base = load_zip_image(out, f"{tool.BLOCK_PREFIX}{name}.png")
                    spec = load_zip_image(out, f"{tool.BLOCK_PREFIX}{name}_s.png")
                    normal = load_zip_image(out, f"{tool.BLOCK_PREFIX}{name}_n.png")
                    self.assertEqual(spec.mode, "RGBA")
                    self.assertEqual(normal.mode, "RGBA")
                    self.assertEqual(spec.size, base.size)
                    self.assertEqual(normal.size, base.size)

                    spec_pixels = set(rgba_pixels(spec))
                    self.assertEqual(spec_pixels, {expected_s})
                    self.assertEqual(set().union(*(set(px) for px in spec_pixels)), set(expected_s))
                    spec_alphas = {px[3] for px in rgba_pixels(spec)}
                    self.assertEqual(spec_alphas, {expected_s[3]})

                    normal_pixels = rgba_pixels(normal)
                    self.assertEqual(normal.getpixel((0, 0)), (128, 128, 255, 255))
                    self.assertEqual(
                        normal.getpixel((4, 4)), (128 + amplitude, 128 + amplitude, 255, 255)
                    )
                    self.assertEqual(
                        normal.getpixel((12, 12)), (128 - amplitude, 128 - amplitude, 255, 255)
                    )
                    reds = {px[0] for px in normal_pixels}
                    greens = {px[1] for px in normal_pixels}
                    self.assertEqual(min(reds), 128 - amplitude)
                    self.assertEqual(max(reds), 128 + amplitude)
                    self.assertEqual(min(greens), 128 - amplitude)
                    self.assertEqual(max(greens), 128 + amplitude)
                    self.assertEqual({px[2] for px in normal_pixels}, {255})
                    self.assertEqual({px[3] for px in normal_pixels}, {255})

        self.assertEqual(tool.MILD_SPECULAR[3], 0)
        self.assertEqual(tool.METALLIC_SPECULAR[3], 0)
        self.assertEqual(tool.EMISSIVE_SPECULAR[3], 100)
        self.assertGreater(tool.NORMAL_AMPLITUDE["metallic"], tool.NORMAL_AMPLITUDE["mild"])

    def test_normal_origin_is_neutral_and_animation_frames_are_independent(self) -> None:
        # 16 wide x 32 tall: G uses a 16 px period per animation frame, not 32.
        self.assertEqual(tool.normal_pixel("mild", 0, 0, 16, 32), (128, 128, 255, 255))
        self.assertEqual(tool.normal_pixel("mild", 0, 4, 16, 32), (128, 152, 255, 255))
        self.assertEqual(tool.normal_pixel("mild", 0, 16, 16, 32), (128, 128, 255, 255))
        self.assertEqual(tool.normal_pixel("mild", 0, 20, 16, 32), (128, 152, 255, 255))
        self.assertEqual(tool.normal_pixel("mild", 0, 12, 16, 32), (128, 104, 255, 255))
        # Non-multiple height: one period across the full height.
        self.assertEqual(tool.normal_pixel("metallic", 0, 6, 16, 24), (128, 128 + 72, 255, 255))
        self.assertEqual(tool.normal_pixel("metallic", 0, 18, 16, 24), (128, 128 - 72, 255, 255))
        self.assertEqual(tool.normal_pixel("metallic", 12, 0, 16, 24), (128 - 72, 128, 255, 255))

    def test_realistic_mode_selected_subset_values_and_slight_bump(self) -> None:
        blocks = {
            "stone": (16, 16, "RGBA"),
            "oak_planks": (16, 16, "RGBA"),
            "oak_leaves": (16, 16, "RGBA"),
            "dirt": (16, 16, "RGBA"),
            "grass_block_top": (16, 16, "RGBA"),
            "water_still": (32, 16, "RGBA"),
            "oak_log": (16, 16, "RGBA"),
            "iron_block": (16, 16, "RGBA"),
            "diamond_ore": (16, 16, "RGBA"),
        }
        jar = self.tmp / "realistic-client.jar"
        payload = write_tiny_jar(jar, blocks)
        out = self.tmp / f"realistic-{tool.PACK_FILE_NAME}"
        result = tool.build_pack("realistic", jar, out)
        expected_specular = {
            "stone": (90, 128, 0, 0),
            "oak_planks": (150, 128, 0, 0),
            "oak_leaves": (50, 128, 0, 0),
            "dirt": (80, 128, 0, 0),
            "grass_block_top": (64, 128, 0, 0),
            "water_still": (240, 128, 0, 0),
            "oak_log": (100, 128, 0, 0),
        }
        selected = set(expected_specular)
        excluded = {"iron_block", "diamond_ore"}

        self.assertEqual(result.jar_block_pngs, len(blocks))
        self.assertEqual(result.textures, len(selected))
        self.assertEqual(result.skipped_textures, len(excluded))
        self.assertEqual(result.sidecar_images, 2 * len(selected))
        self.assertEqual(result.zip_entries, 1 + 3 * len(selected))
        with zipfile.ZipFile(out) as zf:
            names = set(zf.namelist())
            meta = json.loads(zf.read("pack.mcmeta").decode("utf-8"))
        self.assertEqual(meta["pack"]["pack_format"], 104)
        self.assertIn("realistic", meta["pack"]["description"])
        self.assertIn("synthetic", meta["pack"]["description"].lower())
        for name in selected:
            self.assertIn(f"{tool.BLOCK_PREFIX}{name}.png", names)
            self.assertEqual(
                zf_read(out, f"{tool.BLOCK_PREFIX}{name}.png"), payload[name]
            )
            spec = load_zip_image(out, f"{tool.BLOCK_PREFIX}{name}_s.png")
            normal = load_zip_image(out, f"{tool.BLOCK_PREFIX}{name}_n.png")
            self.assertEqual(set(rgba_pixels(spec)), {expected_specular[name]})
            self.assertEqual(spec.getpixel((0, 0))[3], 0)  # non-emissive
            self.assertEqual(spec.getpixel((0, 0))[1], 128)  # dielectric G
            self.assertEqual(spec.getpixel((0, 0))[2], 0)
        for name in excluded:
            for suffix in ("", "_s", "_n"):
                self.assertNotIn(f"{tool.BLOCK_PREFIX}{name}{suffix}.png", names)
        # Every included base texture is in the selected subset and gets the slight bump.
        included = {
            n[len(tool.BLOCK_PREFIX) : -4]
            for n in names
            if n.startswith(tool.BLOCK_PREFIX) and n.endswith(".png") and not n.endswith(("_s.png", "_n.png"))
        }
        self.assertEqual(included, selected)
        for name in selected:
            normal = load_zip_image(out, f"{tool.BLOCK_PREFIX}{name}_n.png")
            amplitude = tool.NORMAL_AMPLITUDE["realistic"]
            size = load_zip_image(out, f"{tool.BLOCK_PREFIX}{name}.png").size
            self.assertEqual(normal.size, size)
            self.assertEqual(normal.getpixel((0, 0)), (128, 128, 255, 255))
            self.assertEqual({px[3] for px in rgba_pixels(normal)}, {255})
            self.assertEqual({px[2] for px in rgba_pixels(normal)}, {255})
            greens = {px[1] for px in rgba_pixels(normal)}
            self.assertEqual((min(greens), max(greens)), (128 - amplitude, 128 + amplitude))
        self.assertEqual(tool.NORMAL_AMPLITUDE["realistic"], 12)
        self.assertEqual(tool.realistic_roughness("stone"), 90)
        self.assertEqual(tool.realistic_roughness("oak_planks"), 150)
        self.assertEqual(tool.realistic_roughness("oak_leaves"), 50)
        self.assertIsNone(tool.realistic_roughness("iron_block"))
        self.assertIsNone(tool.realistic_roughness("diamond_ore"))
        self.assertEqual(tool.specular_rgba("realistic", "iron_block"), None)

    def test_realistic_mode_rejects_jar_with_no_selected_blocks(self) -> None:
        jar = self.tmp / "metal-only.jar"
        write_tiny_jar(jar, {"iron_block": (16, 16, "RGBA"), "gold_block": (16, 16, "RGBA")})
        out = self.tmp / "should-not-exist" / tool.PACK_FILE_NAME
        with self.assertRaises(tool.PackError):
            tool.build_pack("realistic", jar, out)
        self.assertFalse(out.exists())
        self.assertFalse(out.parent.exists())

    def test_build_rejects_sidecar_name_collision_with_vanilla_block(self) -> None:
        # A vanilla block literally named foo_s.png would collide with foo's _s sidecar.
        jar = self.tmp / "collision.jar"
        write_tiny_jar(
            jar,
            {"foo": (16, 16, "RGBA"), "foo_s": (16, 16, "RGBA")},
        )
        out = self.tmp / "collision" / tool.PACK_FILE_NAME
        with self.assertRaises(tool.PackError) as ctx:
            tool.build_pack("mild", jar, out)
        self.assertIn("collision", str(ctx.exception))
        self.assertFalse(out.exists())
        self.assertEqual(list(out.parent.glob("*.tmp")), [])

    # -- jar discovery ---------------------------------------------------

    def test_discover_client_jar_from_gradle_cache_and_env(self) -> None:
        home = self.tmp / "gradle-home"
        cache = tool.client_jar_cache_dir(home)
        self.assertEqual(
            cache,
            home
            / "caches"
            / "fabric-loom"
            / "minecraftMaven"
            / "net"
            / "minecraft"
            / "minecraft-client-deobf"
            / "26.4",
        )
        client = cache / "minecraft-client-deobf-26.4.jar"
        client.parent.mkdir(parents=True, exist_ok=True)
        client.write_bytes(b"client")
        sources = cache / "minecraft-client-deobf-26.4-sources.jar"
        sources.write_bytes(b"sources")
        os.utime(sources, ns=(client.stat().st_atime_ns, client.stat().st_mtime_ns + 10_000_000_000))
        self.assertEqual(tool.discover_client_jar(home), client)
        with mock.patch.dict(os.environ, {"GRADLE_USER_HOME": str(home)}):
            self.assertEqual(tool.discover_client_jar(), client)
        with self.assertRaises(tool.PackError):
            tool.discover_client_jar(self.tmp / "empty-gradle-home")
        with self.assertRaises(tool.PackError):
            tool.discover_client_jar(home, version="0.0-not-there")

    def test_build_cli_discovers_jar_and_honours_jar_and_output_dir(self) -> None:
        home = self.tmp / "cli-gradle-home"
        client = tool.client_jar_cache_dir(home) / "minecraft-client-deobf-26.4.jar"
        write_tiny_jar(
            client,
            {
                "stone": (16, 16, "RGBA"),
                "oak_planks": (16, 16, "RGBA"),
                "iron_block": (16, 16, "RGBA"),
            },
        )
        out_dir = self.tmp / "cli-out"
        code, stdout, stderr = self.run_cli(
            "build", "--mode", "mild", "--gradle-user-home", home, "--output-dir", out_dir
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("mode: mild", stdout)
        self.assertIn("block PNGs: 3", stdout)
        self.assertIn("textures: 3", stdout)
        built = out_dir / tool.PACK_FILE_NAME
        self.assertTrue(built.is_file())

        # --jar override + realistic subset selection through the CLI.
        override_out = self.tmp / "cli-out-realistic"
        code, stdout, stderr = self.run_cli(
            "build",
            "--mode",
            "realistic",
            "--jar",
            client,
            "--output-dir",
            override_out,
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("textures: 2 (skipped: 1)", stdout)
        with zipfile.ZipFile(override_out / tool.PACK_FILE_NAME) as zf:
            meta = json.loads(zf.read("pack.mcmeta").decode("utf-8"))
            self.assertIn("realistic", meta["pack"]["description"])
            self.assertIn(f"{tool.BLOCK_PREFIX}stone_s.png", zf.namelist())
            self.assertNotIn(f"{tool.BLOCK_PREFIX}iron_block.png", zf.namelist())

    # -- target directory resolution ------------------------------------

    def test_resolve_minecraft_dir_layouts_and_exclusivity(self) -> None:
        inst, mc = self.make_instance("prism", "minecraft")
        (mc / "options.txt").write_text("resourcePacks:[]\n", encoding="utf-8")
        self.assertEqual(tool.resolve_minecraft_dir(inst, None), mc)
        self.assertEqual(tool.resolve_minecraft_dir(None, mc), mc)

        inst2, mc2 = self.make_instance("multi", ".minecraft")
        (mc2 / "options.txt").write_text("resourcePacks:[]\n", encoding="utf-8")
        self.assertEqual(tool.resolve_minecraft_dir(inst2, None), mc2)

        inst3 = self.tmp / "flat"
        inst3.mkdir()
        (inst3 / "options.txt").write_text("resourcePacks:[]\n", encoding="utf-8")
        self.assertEqual(tool.resolve_minecraft_dir(inst3, None), inst3)

        with self.assertRaises(tool.PackError):
            tool.resolve_minecraft_dir(None, None)
        with self.assertRaises(tool.PackError):
            tool.resolve_minecraft_dir(inst, mc)
        with self.assertRaises(tool.PackError):
            tool.resolve_minecraft_dir(self.tmp / "does-not-exist", None)
        empty_inst = self.tmp / "empty-instance"
        empty_inst.mkdir()
        with self.assertRaises(tool.PackError):
            tool.resolve_minecraft_dir(empty_inst, None)
        with self.assertRaises(tool.PackError):
            tool.resolve_minecraft_dir(None, self.tmp / "no-such-mc-dir")

    # -- options.txt helpers --------------------------------------------

    def test_options_parser_writer_edge_cases(self) -> None:
        text = 'version:4189\nresourcePacks:["vanilla"]\nrenderDistance:12\n'
        self.assertEqual(tool.read_resource_packs(text), ["vanilla"])
        same = tool.replace_resource_packs(text, ["vanilla"])
        self.assertEqual(same, text)
        changed = tool.replace_resource_packs(text, ["vanilla", tool.PACK_ENTRY])
        self.assertEqual(
            changed,
            'version:4189\nresourcePacks:["vanilla","file/LabPBRTest.zip"]\nrenderDistance:12\n',
        )

        crlf = 'version:4189\r\nresourcePacks:["vanilla"]\r\nrenderDistance:12\r\n'
        self.assertEqual(
            tool.replace_resource_packs(crlf, ["vanilla", tool.PACK_ENTRY]),
            'version:4189\r\nresourcePacks:["vanilla","file/LabPBRTest.zip"]\r\nrenderDistance:12\r\n',
        )
        bom = '\ufeffresourcePacks:["vanilla"]\n'
        self.assertEqual(tool.read_resource_packs(bom), ["vanilla"])
        self.assertEqual(
            tool.replace_resource_packs(bom, ["vanilla", tool.PACK_ENTRY]),
            '\ufeffresourcePacks:["vanilla","file/LabPBRTest.zip"]\n',
        )
        # Missing line is appended, using CRLF when the file uses it.
        self.assertEqual(
            tool.replace_resource_packs("version:1\r\nother:2\r\n", ["vanilla"]),
            'version:1\r\nother:2\r\nresourcePacks:["vanilla"]\r\n',
        )
        self.assertEqual(
            tool.replace_resource_packs("version:1", ["vanilla"]),
            'version:1\nresourcePacks:["vanilla"]\n',
        )
        # Non-ASCII pack names stay readable instead of \\u escapes.
        unicode_text = tool.replace_resource_packs(text, ["vanille", "file/Été.zip"])
        self.assertIn('"file/Été.zip"', unicode_text)
        self.assertEqual(tool.read_resource_packs(unicode_text), ["vanille", "file/Été.zip"])

        for bad in (
            "resourcePacks:not-json\n",
            'resourcePacks:{"a":1}\n',
            'resourcePacks:["a",1]\n',
            "resourcePacks:[]\nresourcePacks:[]\n",
            "version:4189\n",
        ):
            with self.subTest(text=bad):
                with self.assertRaises(tool.PackError):
                    tool.read_resource_packs(bad)

        self.assertEqual(tool.apply_pack_entry(["vanilla"]), ["vanilla", tool.PACK_ENTRY])
        self.assertEqual(tool.apply_pack_entry([]), ["vanilla", tool.PACK_ENTRY])
        self.assertEqual(
            tool.apply_pack_entry(["vanilla", "fabric", "file/Other.zip"]),
            ["vanilla", "fabric", "file/Other.zip", tool.PACK_ENTRY],
        )
        self.assertEqual(
            tool.apply_pack_entry(["vanilla", tool.PACK_ENTRY, "fabric"]),
            ["vanilla", "fabric", tool.PACK_ENTRY],
        )
        self.assertEqual(
            tool.remove_pack_entry(["vanilla", tool.PACK_ENTRY, "fabric"]), ["vanilla", "fabric"]
        )
        self.assertEqual(tool.remove_pack_entry(["vanilla"]), ["vanilla"])

    # -- install / uninstall roundtrips --------------------------------

    def test_install_status_uninstall_roundtrip_on_prism_layout(self) -> None:
        inst, mc = self.make_instance("roundtrip-inst", "minecraft")
        options = mc / "options.txt"
        original = (
            b"version:4189\r\n"
            b'resourcePacks:["vanilla"]\r\n'
            b"incompatibleResourcePacks:[]\r\n"
            b"autoJump:false\r\n"
        )
        options.write_bytes(original)
        built = self.build("emissive")
        backup = mc / tool.BACKUP_FILE_NAME
        installed_zip = mc / "resourcepacks" / tool.PACK_FILE_NAME
        expected_options = original.replace(
            b'resourcePacks:["vanilla"]',
            b'resourcePacks:["vanilla","file/LabPBRTest.zip"]',
        )

        code, stdout, stderr = self.run_cli(
            "install", "--instance-dir", inst, "--zip", built
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("installed:", stdout)
        self.assertIn("backup: created", stdout)
        self.assertEqual(backup.read_bytes(), original)
        self.assertEqual(options.read_bytes(), expected_options)
        self.assertTrue(installed_zip.is_file())
        self.assertEqual(installed_zip.read_bytes(), built.read_bytes())

        code, stdout, stderr = self.run_cli("status", "--instance-dir", inst)
        self.assertEqual(code, 0, stderr)
        self.assertIn('resourcePacks: ["vanilla","file/LabPBRTest.zip"]', stdout)
        self.assertIn("pack entry file/LabPBRTest.zip: present", stdout)
        self.assertIn("backup options.txt.pre-labpbr-test: present", stdout)
        self.assertIn("installed zip: present", stdout)

        # Idempotent second install: no write of options, backup or zip.
        options_before = options.read_bytes()
        backup_before = backup.read_bytes()
        with mock.patch.object(tool, "_write_atomic", wraps=tool._write_atomic) as write_spy:
            code, stdout, stderr = self.run_cli(
                "install", "--instance-dir", inst, "--zip", built
            )
        self.assertEqual(code, 0, stderr)
        self.assertIn("already installed", stdout)
        self.assertEqual(write_spy.call_count, 0)
        self.assertEqual(options.read_bytes(), options_before)
        self.assertEqual(backup.read_bytes(), backup_before)

        code, stdout, stderr = self.run_cli("uninstall", "--instance-dir", inst)
        self.assertEqual(code, 0, stderr)
        self.assertIn("restored options.txt from backup", stdout)
        self.assertEqual(options.read_bytes(), original)
        self.assertFalse(backup.exists())
        self.assertFalse(installed_zip.exists())

        code, stdout, stderr = self.run_cli("status", "--instance-dir", inst)
        self.assertEqual(code, 0, stderr)
        self.assertIn('resourcePacks: ["vanilla"]', stdout)
        self.assertIn("pack entry file/LabPBRTest.zip: absent", stdout)
        self.assertIn("backup options.txt.pre-labpbr-test: absent", stdout)
        self.assertIn("installed zip: absent", stdout)

        # Idempotent second uninstall: options untouched, nothing to remove.
        with mock.patch.object(tool, "_write_atomic", wraps=tool._write_atomic) as write_spy:
            code, stdout, stderr = self.run_cli("uninstall", "--instance-dir", inst)
        self.assertEqual(code, 0, stderr)
        self.assertIn("pack entry not present", stdout)
        self.assertEqual(write_spy.call_count, 0)
        self.assertEqual(options.read_bytes(), original)
        self.assertFalse(backup.exists())
        self.assertFalse(installed_zip.exists())

    def test_empty_and_extra_resource_packs_are_handled_safely(self) -> None:
        built = self.build("mild")

        # MultiMC-style .minecraft directory, starting from an empty list.
        inst_a, mc_a = self.make_instance("empty-packs", ".minecraft")
        options_a = mc_a / "options.txt"
        original_a = b"resourcePacks:[]\nrenderDistance:12\n"
        options_a.write_bytes(original_a)
        code, stdout, stderr = self.run_cli("install", "--instance-dir", inst_a, "--zip", built)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(
            options_a.read_bytes(),
            b'resourcePacks:["vanilla","file/LabPBRTest.zip"]\nrenderDistance:12\n',
        )
        self.assertEqual((mc_a / tool.BACKUP_FILE_NAME).read_bytes(), original_a)
        code, stdout, stderr = self.run_cli("uninstall", "--instance-dir", inst_a)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(options_a.read_bytes(), original_a)
        self.assertFalse((mc_a / tool.BACKUP_FILE_NAME).exists())

        # Explicit --minecraft-dir with other user packs: keep them, append ours last.
        mc_b = self.tmp / "direct-mc"
        mc_b.mkdir()
        options_b = mc_b / "options.txt"
        original_b = b'resourcePacks:["vanilla","fabric","file/Other.zip"]\nfoo:bar\n'
        options_b.write_bytes(original_b)
        code, stdout, stderr = self.run_cli("install", "--minecraft-dir", mc_b, "--zip", built)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(
            options_b.read_bytes(),
            b'resourcePacks:["vanilla","fabric","file/Other.zip","file/LabPBRTest.zip"]\nfoo:bar\n',
        )
        code, stdout, stderr = self.run_cli("uninstall", "--minecraft-dir", mc_b)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(options_b.read_bytes(), original_b)

    def test_existing_backup_is_refused_until_force_then_preserved_by_reinstall(self) -> None:
        inst, mc = self.make_instance("backup-guard", "minecraft")
        options = mc / "options.txt"
        original = b'version:4189\nresourcePacks:["vanilla"]\nrenderDistance:12\n'
        options.write_bytes(original)
        backup = mc / tool.BACKUP_FILE_NAME
        sentinel = b"PRE-EXISTING BACKUP THAT MUST NOT BE OVERWRITTEN\n"
        backup.write_bytes(sentinel)
        installed_zip = mc / "resourcepacks" / tool.PACK_FILE_NAME
        built = self.build("metallic")

        code, stdout, stderr = self.run_cli("install", "--instance-dir", inst, "--zip", built)
        self.assertEqual(code, 2)
        self.assertIn("refusing to overwrite", stderr)
        self.assertIn("--force", stderr)
        self.assertEqual(backup.read_bytes(), sentinel)
        self.assertEqual(options.read_bytes(), original)
        self.assertFalse(installed_zip.exists())

        code, stdout, stderr = self.run_cli(
            "install", "--instance-dir", inst, "--zip", built, "--force"
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("backup: replaced", stdout)
        self.assertEqual(backup.read_bytes(), original)
        self.assertEqual(
            options.read_bytes(),
            b'version:4189\nresourcePacks:["vanilla","file/LabPBRTest.zip"]\nrenderDistance:12\n',
        )
        self.assertTrue(installed_zip.is_file())
        forced_backup = backup.read_bytes()

        # Reinstall with the entry already listed is idempotent and never rewrites the backup.
        with mock.patch.object(tool, "_write_atomic", wraps=tool._write_atomic) as write_spy:
            code, stdout, stderr = self.run_cli("install", "--instance-dir", inst, "--zip", built)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(write_spy.call_count, 0)
        self.assertEqual(backup.read_bytes(), forced_backup)

        # Even with --force, an already-installed pack leaves the original backup alone.
        code, stdout, stderr = self.run_cli(
            "install", "--instance-dir", inst, "--zip", built, "--force"
        )
        self.assertEqual(code, 0, stderr)
        self.assertEqual(backup.read_bytes(), forced_backup)

        code, stdout, stderr = self.run_cli("uninstall", "--instance-dir", inst)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(options.read_bytes(), original)
        self.assertFalse(backup.exists())
        self.assertFalse(installed_zip.exists())

    def test_install_reuses_backup_that_already_equals_current_options(self) -> None:
        # Simulates an interrupted earlier install: the backup was written, options were not.
        inst, mc = self.make_instance("interrupted-install", "minecraft")
        options = mc / "options.txt"
        original = b'resourcePacks:["vanilla"]\nrenderDistance:12\n'
        options.write_bytes(original)
        backup = mc / tool.BACKUP_FILE_NAME
        backup.write_bytes(original)
        built = self.build("mild")

        code, stdout, stderr = self.run_cli("install", "--instance-dir", inst, "--zip", built)
        self.assertEqual(code, 0, stderr)
        self.assertIn("backup: preserved", stdout)
        self.assertEqual(backup.read_bytes(), original)
        self.assertEqual(
            options.read_bytes(),
            b'resourcePacks:["vanilla","file/LabPBRTest.zip"]\nrenderDistance:12\n',
        )
        code, stdout, stderr = self.run_cli("uninstall", "--instance-dir", inst)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(options.read_bytes(), original)
        self.assertFalse(backup.exists())

    def test_uninstall_without_backup_only_removes_the_file_entry_and_zip(self) -> None:
        mc = self.tmp / "no-backup-mc"
        mc.mkdir()
        options = mc / "options.txt"
        original = (
            b"version:4189\n"
            b'resourcePacks:["vanilla","file/Other.zip","file/LabPBRTest.zip"]\n'
            b"renderDistance:12\n"
        )
        options.write_bytes(original)
        installed_zip = mc / "resourcepacks" / tool.PACK_FILE_NAME
        installed_zip.parent.mkdir(parents=True)
        installed_zip.write_bytes(b"stale zip sentinel")

        code, stdout, stderr = self.run_cli("uninstall", "--minecraft-dir", mc)
        self.assertEqual(code, 0, stderr)
        self.assertIn("removed file/LabPBRTest.zip from resourcePacks", stdout)
        self.assertEqual(
            options.read_bytes(),
            b'version:4189\nresourcePacks:["vanilla","file/Other.zip"]\nrenderDistance:12\n',
        )
        self.assertFalse(installed_zip.exists())
        self.assertFalse((mc / tool.BACKUP_FILE_NAME).exists())

        with mock.patch.object(tool, "_write_atomic", wraps=tool._write_atomic) as write_spy:
            code, stdout, stderr = self.run_cli("uninstall", "--minecraft-dir", mc)
        self.assertEqual(code, 0, stderr)
        self.assertIn("pack entry not present", stdout)
        self.assertEqual(write_spy.call_count, 0)

        # No options.txt and no backup is already uninstalled; still exit 0.
        empty_mc = self.tmp / "empty-mc"
        empty_mc.mkdir()
        code, stdout, stderr = self.run_cli("uninstall", "--minecraft-dir", empty_mc)
        self.assertEqual(code, 0, stderr)
        self.assertFalse((empty_mc / "options.txt").exists())

    def test_install_rejects_missing_or_incompatible_zip_before_touching_options(self) -> None:
        mc = self.tmp / "validate-mc"
        mc.mkdir()
        options = mc / "options.txt"
        original = b'resourcePacks:["vanilla"]\n'
        options.write_bytes(original)

        code, stdout, stderr = self.run_cli(
            "install", "--minecraft-dir", mc, "--zip", self.tmp / "missing.zip"
        )
        self.assertEqual(code, 2)
        self.assertIn("not found", stderr)
        self.assertEqual(options.read_bytes(), original)
        self.assertFalse((mc / tool.BACKUP_FILE_NAME).exists())
        self.assertFalse((mc / "resourcepacks" / tool.PACK_FILE_NAME).exists())

        no_meta = self.tmp / "no-meta.zip"
        with zipfile.ZipFile(no_meta, "w") as zf:
            zf.writestr(f"{tool.BLOCK_PREFIX}stone.png", make_base_png(1))
        code, stdout, stderr = self.run_cli("install", "--minecraft-dir", mc, "--zip", no_meta)
        self.assertEqual(code, 2)
        self.assertIn("pack.mcmeta", stderr)
        self.assertEqual(options.read_bytes(), original)
        self.assertFalse((mc / tool.BACKUP_FILE_NAME).exists())

        valid_meta = tool.pack_mcmeta("mild")
        for label, mutate in (
            ("old-pack-format", lambda p: p.update({"pack_format": 103})),
            ("no-min-format", lambda p: p.pop("min_format")),
            ("wrong-max-format", lambda p: p.update({"max_format": [105, 0]})),
        ):
            with self.subTest(label=label):
                meta = json.loads(json.dumps(valid_meta))
                mutate(meta["pack"])
                bad = self.tmp / f"bad-{label}.zip"
                make_meta_zip(bad, json.dumps(meta))
                code, stdout, stderr = self.run_cli("install", "--minecraft-dir", mc, "--zip", bad)
                self.assertEqual(code, 2)
                self.assertIn("pack format 104", stderr)
                self.assertEqual(options.read_bytes(), original)
                self.assertFalse((mc / tool.BACKUP_FILE_NAME).exists())
                self.assertFalse((mc / "resourcepacks" / tool.PACK_FILE_NAME).exists())

        # Sanity: the unmodified metadata zip is accepted.
        good = self.tmp / "good-meta.zip"
        make_meta_zip(good, json.dumps(valid_meta))
        code, stdout, stderr = self.run_cli("install", "--minecraft-dir", mc, "--zip", good)
        self.assertEqual(code, 0, stderr)
        self.assertEqual((mc / tool.BACKUP_FILE_NAME).read_bytes(), original)


def zf_read(zip_path: Path, member: str) -> bytes:
    with zipfile.ZipFile(zip_path) as zf:
        return zf.read(member)


if __name__ == "__main__":
    unittest.main()
