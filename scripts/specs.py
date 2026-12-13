#!/usr/bin/env python3
"""specs - pinned, machine-readable reference layer for mc-redstone-dx12.

The problem this solves: agents answer API questions from memory and waste time on
deprecated or invented specs. This tool makes the *sources* deterministic:

  docs/specs/sources.json   curated registry: canonical/human/machine sources,
                            pinned upstream refs + content hashes, local oracles,
                            use-for / not-for notes and deprecation traps.
  docs/specs/anchors.json   generated index: section anchors for the Java specs,
                            page lists for D3D12/Fabric/Minecraft docs, D3D12
                            learn TOC. URLs + titles only, no vendored content.
  docs/SPECS.md             the agent-facing workflow.

Commands (all accept --json):

  python scripts/specs.py index            # ONLINE: re-pin upstream refs + rebuild anchors.json
  python scripts/specs.py verify           # offline: schema, repo-pin drift, local oracles
  python scripts/specs.py verify --online  # also re-check upstream refs/hashes (warn on drift)
  python scripts/specs.py find "enhanced barriers"
  python scripts/specs.py show d3d12-spec
  python scripts/specs.py oracles          # detect local machine oracles (SDK header, javap, Loom jar)
  python scripts/specs.py decl D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCES
                                           # print the exact local d3d12.h enum/struct block

Exit codes: 0 pass, 1 gate fail, 2 refused/invalid (bad query, no local header, network).
"""
from __future__ import annotations

import argparse
import hashlib
import html
import json
import os
import platform
import re
import sys
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

VERSION = "0.1.0"
ROOT = Path(__file__).resolve().parent.parent
SOURCES_PATH = ROOT / "docs" / "specs" / "sources.json"
ANCHORS_PATH = ROOT / "docs" / "specs" / "anchors.json"
GUIDE_PATH = ROOT / "docs" / "SPECS.md"
SOURCES_SCHEMA = "mc-redstone-dx12/specs/1"
ANCHORS_SCHEMA = "mc-redstone-dx12/specs-anchors/1"
UA = {"User-Agent": "mc-redstone-dx12-specs/%s (repo-local; +https://github.com)" % VERSION}
EXIT_OK, EXIT_FAIL, EXIT_REFUSED = 0, 1, 2

D3D12_REPO = "microsoft/DirectX-Specs"
FABRIC_DOCS_REPO = "FabricMC/fabric-docs"
MOJANG_MANIFEST = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"
FABRIC_META = "https://meta.fabricmc.net/v2/versions"
FABRIC_API_MAVEN = "https://maven.fabricmc.net/net/fabricmc/fabric-api/fabric-api/maven-metadata.xml"
JLS_BASE = "https://docs.oracle.com/javase/specs/jls/se25/html/"
JVMS_BASE = "https://docs.oracle.com/javase/specs/jvms/se25/html/"
JNI_BASE = "https://docs.oracle.com/en/java/javase/25/docs/specs/jni/"
LEARN_D3D12_TOC = "https://learn.microsoft.com/en-us/windows/win32/direct3d12/toc.json"
LEARN_DIRECTX_HUB = "https://learn.microsoft.com/en-us/windows/win32/directx"

# Curated sources. `index` fills the `pin` blocks from upstream; the metadata here
# is what makes an agent choose the right source (and not the deprecated one).
DEFAULT_SOURCES = [
    {
        "id": "d3d12-spec",
        "title": "Direct3D 12 functional specifications (DirectX-Specs)",
        "authority": "canonical",
        "kind": "git-markdown-index",
        "url": "https://microsoft.github.io/DirectX-Specs/",
        "repo": "https://github.com/microsoft/DirectX-Specs",
        "license": "CC-BY-4.0 (documents) / MIT (code)",
        "attribution": "Microsoft DirectX-Specs, CC BY 4.0",
        "useFor": ["D3D12 feature semantics", "enhanced barriers", "work graphs", "tile mappings",
                   "SDK-version feature checks", "barrier/queue/resource rules"],
        "notFor": ["exact enum values or struct layouts (use the installed d3d12.h)",
                   "features not present in the installed Windows SDK",
                   "driver-specific behavior"],
        "notes": "Functional specs for D3D12 features. Many documents are proposals gated by SDK and "
                 "driver support; start with d3d/D3D12CheckFeatureSupportWithSDKVersion.md and confirm "
                 "against the installed header. Indexed at a pinned commit.",
        "tags": ["d3d12", "dx12", "gpu", "graphics", "spec", "barriers", "work-graphs"],
    },
    {
        "id": "learn-directx",
        "title": "Microsoft Learn: DirectX graphics and gaming",
        "authority": "human",
        "kind": "html-hub",
        "url": LEARN_DIRECTX_HUB,
        "repo": "https://github.com/MicrosoftDocs/win32",
        "license": "Microsoft docs terms (link only)",
        "useFor": ["background and how-to prose", "getting-started material", "tooling overview"],
        "notFor": ["normative API semantics", "exact values", "anything you would cite as a contract"],
        "notes": "Hub page metadata is stale (ms.date 2018-05-31) and deep D3D12 learn URLs moved: most "
                 "legacy /windows/win32/direct3d12/*-programming-guide URLs returned 404 on 2026-12-12. "
                 "Navigate from learn-d3d12-toc, and prefer DirectX-Specs + d3d12.h for facts.",
        "tags": ["learn", "docs", "directx", "human"],
    },
    {
        "id": "learn-d3d12-toc",
        "title": "Microsoft Learn D3D12 documentation TOC (machine-readable)",
        "authority": "human-index",
        "kind": "learn-toc-json",
        "url": LEARN_D3D12_TOC,
        "license": "Microsoft docs terms (link/title index only)",
        "useFor": ["finding the current learn URL for a D3D12 topic", "browsing titles offline"],
        "notFor": ["normative API semantics"],
        "notes": "The learn TOC JSON is the machine-readable way to resolve topic titles to URLs; the "
                 "HTML docs themselves still change independently. Indexed with a response hash.",
        "tags": ["learn", "d3d12", "index", "toc"],
    },
    {
        "id": "jls25",
        "title": "Java SE 25 Java Language Specification (JLS)",
        "authority": "canonical",
        "kind": "html-toc-anchors",
        "url": JLS_BASE + "index.html",
        "license": "Oracle Java SE Specification License (link/anchor index only)",
        "attribution": "Oracle Java SE 25 JLS",
        "useFor": ["language semantics", "type/name rules", "binary compatibility (§13)",
                   "definite assignment and nullness rules", "switch/pattern rules"],
        "notFor": ["class-file layout or bytecode (use jvms25)", "actual library signatures (use javap)",
                   "anything about Java 21/17"],
        "notes": "This repo targets Java 25. The Java SE 21/17 spec pages are NOT authoritative here; "
                 "cite se25 anchors only. Anchors are extracted from the official TOC.",
        "tags": ["java", "jls", "se25", "language"],
    },
    {
        "id": "jvms25",
        "title": "Java SE 25 Java Virtual Machine Specification (JVMS)",
        "authority": "canonical",
        "kind": "html-toc-anchors",
        "url": JVMS_BASE + "index.html",
        "license": "Oracle Java SE Specification License (link/anchor index only)",
        "attribution": "Oracle Java SE 25 JVMS",
        "useFor": ["class file format (§4)", "descriptors and signatures", "bytecode instructions (§6)",
                   "verification and linkage rules", "constant pool / access flags"],
        "notFor": ["language-level semantics (use jls25)", "actual shipped class signatures (use javap)"],
        "notes": "The class-file contract for JNI/mixin work. Pair it with javap output from the exact "
                 "jar the build compiles against.",
        "tags": ["java", "jvms", "se25", "classfile", "bytecode", "jni"],
    },
    {
        "id": "jni25",
        "title": "Java Native Interface (JNI) specification, Java SE 25",
        "authority": "canonical",
        "kind": "html-pages-anchors",
        "url": JNI_BASE + "index.html",
        "license": "Oracle Java SE Specification License (link/anchor index only)",
        "attribution": "Oracle JNI specification",
        "useFor": ["JNI function semantics", "type/method/field IDs", "local/global references",
                   "critical sections", "invocation API"],
        "notFor": ["actual native export list of dx12_mc.dll (use dumpbin + the JNI bridge sources)"],
        "notes": "The compiled contract on this repo is jni.h from the pinned JDK plus the 173 "
                 "dx12_mc.dll exports; the spec explains semantics.",
        "tags": ["java", "jni", "native", "se25"],
    },
    {
        "id": "java-api25",
        "title": "Java SE 25 API documentation (Javadoc)",
        "authority": "canonical",
        "kind": "html-api",
        "url": "https://docs.oracle.com/en/java/javase/25/docs/api/",
        "license": "Oracle documentation terms (link only)",
        "useFor": ["platform library behavior", "io/nio, concurrency, management APIs"],
        "notFor": ["actual signatures in the jars being compiled (use javap on the pinned JDK)"],
        "notes": "Use for behavior; use javap for the compiled contract.",
        "tags": ["java", "api", "se25", "javadoc"],
    },
    {
        "id": "fabric-docs",
        "title": "Fabric developer documentation (docs.fabricmc.net)",
        "authority": "canonical",
        "kind": "git-markdown-index",
        "url": "https://docs.fabricmc.net/develop/",
        "repo": "https://github.com/FabricMC/fabric-docs",
        "license": "CC-BY-NC-SA-4.0 (link/title index only)",
        "attribution": "FabricMC fabric-docs, CC BY-NC-SA 4.0",
        "useFor": ["Fabric loader/Loom setup", "events", "mixins/class tweakers", "networking",
                   "data generation", "automatic testing", "porting guides"],
        "notFor": ["exact API signatures for the pinned versions (use the pinned Fabric API jar/javadoc)",
                   "Minecraft internals (use the remapped client jar + javap)"],
        "notes": "The docs site tracks current stable and can describe a newer loader/API than this repo "
                 "pins. Treat gradle.properties as authoritative, then the docs as explanation. "
                 "Indexed from the pinned docs repo commit.",
        "tags": ["fabric", "docs", "loader", "loom", "mixin", "events", "minecraft"],
    },
    {
        "id": "fabric-meta",
        "title": "Fabric meta API v2 (loader / intermediary / game versions)",
        "authority": "machine",
        "kind": "remote-json",
        "url": FABRIC_META,
        "license": "FabricMC meta API (public)",
        "useFor": ["authoritative loader/intermediary versions", "game-version availability",
                   "machine validation of the pinned Fabric loader"],
        "notFor": ["API documentation"],
        "notes": "Machine source for what Fabric actually ships; the repo pin still decides what we use.",
        "tags": ["fabric", "meta", "loader", "json", "machine"],
    },
    {
        "id": "fabric-api-maven",
        "title": "Fabric API Maven metadata",
        "authority": "machine",
        "kind": "remote-xml",
        "url": FABRIC_API_MAVEN,
        "license": "FabricMC (public Maven metadata)",
        "useFor": ["upstream Fabric API versions available for the pinned game version"],
        "notFor": ["API documentation"],
        "notes": "Information only: Fabric API upgrades are an owner-gated dependency change.",
        "tags": ["fabric", "api", "maven", "machine"],
    },
    {
        "id": "minecraft-version-manifest",
        "title": "Mojang version manifest v2 (machine-readable)",
        "authority": "machine",
        "kind": "remote-json",
        "url": MOJANG_MANIFEST,
        "license": "Mojang (public launcher metadata)",
        "useFor": ["resolving the exact 26.4 version JSON", "release type/date", "latest release id"],
        "notFor": ["game/API documentation"],
        "notes": "The manifest is the root of all other machine-readable Minecraft facts.",
        "tags": ["minecraft", "mojang", "manifest", "json", "machine"],
    },
    {
        "id": "minecraft-26-4-version",
        "title": "Minecraft 26.4 version JSON (client jar, assets, Java version)",
        "authority": "machine",
        "kind": "remote-json",
        "url": "https://piston-meta.mojang.com/",
        "license": "Mojang (public launcher metadata)",
        "useFor": ["pinned client.jar sha1/size", "required Java major version",
                   "assets index", "main class"],
        "notFor": ["API documentation", "mappings (the 26.4 JSON has no client_mappings download)"],
        "notes": "Pinned by sha1 from the manifest. The compile-time contract is the Loom-remapped "
                 "client jar (see oracle loom-remapped-client-jar) plus javap; there is no official "
                 "Minecraft API documentation.",
        "tags": ["minecraft", "26.4", "version", "json", "machine"],
    },
    {
        "id": "minecraft-wiki",
        "title": "Minecraft Wiki (community)",
        "authority": "community",
        "kind": "html-wiki",
        "url": "https://minecraft.wiki/",
        "license": "Community wiki (link only)",
        "useFor": ["gameplay mechanics", "data-pack/resource-pack behavior", "version history"],
        "notFor": ["API/renderer contracts", "exact client class or method signatures",
                   "anything the pinned jar can answer"],
        "notes": "Community-maintained and versioned; never cite it for API truth. The pinned client "
                 "jar + javap and the Mojang metadata are authoritative.",
        "tags": ["minecraft", "wiki", "community", "gameplay"],
    },
]

REQUIRED_SOURCE_IDS = [
    "d3d12-spec", "learn-directx", "learn-d3d12-toc", "jls25", "jvms25", "jni25", "java-api25",
    "fabric-docs", "fabric-meta", "fabric-api-maven", "minecraft-version-manifest",
    "minecraft-26-4-version", "minecraft-wiki",
]

DEFAULT_ORACLES = [
    {
        "id": "windows-sdk-d3d12-headers",
        "title": "Installed Windows SDK d3d12.h / d3d12sdklayers.h",
        "kind": "local-files",
        "authority": "oracle",
        "discovery": "python scripts/specs.py oracles --json",
        "useFor": ["exact enum values and flags", "struct field order/size", "interface methods",
                   "minimum SDK version gates"],
        "notFor": ["explanations of feature semantics (use d3d12-spec)"],
        "notes": "The C header compiled into the DLL is the executable contract; a spec document "
                 "cannot overrule the header the build actually uses. `specs.py decl <symbol>` prints "
                 "the block.",
        "tags": ["d3d12", "header", "sdk", "oracle", "local"],
    },
    {
        "id": "jdk-javap",
        "title": "Pinned JDK 25 javap (compiled JDK contract)",
        "kind": "local-command",
        "authority": "oracle",
        "discovery": "python scripts/specs.py oracles --json",
        "useFor": ["actual method/field signatures", "descriptors", "annotation/mixin targets",
                   "bytecode behavior (javap -c)"],
        "notFor": ["language rules (use jls25)"],
        "notes": "Run javap -p/-c on the exact jar the build compiles against. AGENTS.md already "
                 "requires javap verification for every mixin target.",
        "tags": ["java", "javap", "jdk", "oracle", "local"],
    },
    {
        "id": "loom-remapped-client-jar",
        "title": "Loom-remapped Minecraft 26.4 client jar",
        "kind": "local-file",
        "authority": "oracle",
        "discovery": "python scripts/specs.py oracles --json",
        "useFor": ["the real Minecraft class/method/field contract", "mixin targets",
                   "descriptor verification"],
        "notFor": ["gameplay semantics", "any other Minecraft version"],
        "notes": "Located under GRADLE_USER_HOME/caches/fabric-loom/<mc>/. This is the closest thing "
                 "this project has to official Minecraft API documentation.",
        "tags": ["minecraft", "26.4", "loom", "jar", "oracle", "local"],
    },
    {
        "id": "mojang-minecraft-info-json",
        "title": "Loom mojang_minecraft_info.json (pinned 26.4 metadata)",
        "kind": "local-file",
        "authority": "oracle",
        "discovery": "python scripts/specs.py oracles --json",
        "useFor": ["confirming the exact game metadata Loom resolved", "asset index", "Java version"],
        "notFor": ["API docs"],
        "notes": "Next to the Loom client jar; mirrors the Mojang version JSON for the build's MC.",
        "tags": ["minecraft", "26.4", "loom", "json", "oracle", "local"],
    },
    {
        "id": "d3d12-debug-layer",
        "title": "D3D12 debug layer / validation output (runtime oracle)",
        "kind": "runtime",
        "authority": "oracle",
        "discovery": "DX12_DEBUG_LAYER=1 (see scripts/check.ps1); dll-diag-validation.log",
        "useFor": ["whether a command list/barrier/descriptor use is legal", "debug messages and IDs",
                   "validation-first triage"],
        "notFor": ["performance conclusions", "features the layer does not model"],
        "notes": "The debug layer is the runtime arbiter for legality. AGENTS.md hazard list is the "
                 "accumulated version of what it caught.",
        "tags": ["d3d12", "debug-layer", "validation", "oracle", "runtime"],
    },
]

REQUIRED_ORACLE_IDS = [o["id"] for o in DEFAULT_ORACLES]


class SpecError(Exception):
    def __init__(self, code: int, message: str, detail=None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.detail = detail


# ---------------------------------------------------------------------------
# small utilities
# ---------------------------------------------------------------------------

def now_ts() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def rel(path: Path) -> str:
    try:
        return str(path.resolve().relative_to(ROOT.resolve())).replace("\\", "/")
    except ValueError:
        return str(path)


def read_json(path: Path, default=None):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError:
        if default is not None:
            return default
        raise SpecError(EXIT_REFUSED, f"missing file: {rel(path)}")
    except json.JSONDecodeError as exc:
        raise SpecError(EXIT_REFUSED, f"invalid JSON: {rel(path)}", str(exc))


def write_json_atomic(path: Path, data, compact: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + f".tmp.{os.getpid()}")
    with open(tmp, "w", encoding="utf-8", newline="\n") as f:
        if compact:
            json.dump(data, f, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        else:
            json.dump(data, f, indent=2, ensure_ascii=False, sort_keys=True)
        f.write("\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def load_local_env() -> None:
    """Apply machine-local toolchain paths (factory/env.local.json, FACTORY_ENV_FILE)."""
    path = None
    if os.environ.get("FACTORY_ENV_FILE"):
        path = Path(os.environ["FACTORY_ENV_FILE"])
    else:
        path = ROOT / "factory" / "env.local.json"
    if not path or not path.exists():
        return
    try:
        data = read_json(path, {})
    except SpecError:
        return
    if isinstance(data, dict):
        for key, value in data.items():
            if isinstance(key, str) and isinstance(value, str) and key not in os.environ:
                os.environ[key] = value


def fetch(url: str, limit: int = 8_000_000, timeout: int = 40, retries: int = 1):
    last = None
    for attempt in range(retries + 1):
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=timeout) as response:
                return response.status, response.read(limit), dict(response.headers)
        except (urllib.error.URLError, OSError) as exc:
            last = exc
            if attempt < retries:
                continue
    raise SpecError(EXIT_REFUSED, f"network fetch failed: {url}", str(last))


def fetch_json(url: str, limit: int = 8_000_000):
    status, data, _ = fetch(url, limit=limit)
    try:
        return status, data, json.loads(data)
    except json.JSONDecodeError as exc:
        raise SpecError(EXIT_REFUSED, f"invalid JSON from {url}", str(exc))


def textify(fragment: str) -> str:
    text = re.sub(r"<script.*?</script>", " ", fragment, flags=re.S | re.I)
    text = re.sub(r"<style.*?</style>", " ", text, flags=re.S | re.I)
    text = re.sub(r"<[^>]+>", "", text)
    text = html.unescape(text)
    return re.sub(r"\s+", " ", text).strip()


def clean_md(text: str) -> str:
    text = re.sub(r"<!--.*?-->", "", text, flags=re.S)
    text = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", text)
    text = text.replace("`", "").replace("**", "").replace("__", "")
    return re.sub(r"\s+", " ", text).strip()


def gradle_pins() -> dict:
    path = ROOT / "java-mod" / "gradle.properties"
    if not path.exists():
        raise SpecError(EXIT_REFUSED, "missing java-mod/gradle.properties (repo pins)")
    pins = {}
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        pins[key.strip()] = value.strip()
    return {
        "minecraft": pins.get("minecraft_version", ""),
        "fabricLoader": pins.get("loader_version", ""),
        "fabricApi": pins.get("fabric_api_version", ""),
    }


# ---------------------------------------------------------------------------
# local oracle discovery
# ---------------------------------------------------------------------------

def find_windows_sdk() -> dict:
    roots = []
    for env_name in ("ProgramFiles(x86)", "ProgramFiles"):
        base = os.environ.get(env_name)
        if base:
            roots.append(Path(base) / "Windows Kits" / "10" / "Include")
    found = []
    for include_root in roots:
        if not include_root.is_dir():
            continue
        for version_dir in include_root.iterdir():
            if not version_dir.is_dir():
                continue
            header = version_dir / "um" / "d3d12.h"
            if header.is_file():
                found.append({
                    "version": version_dir.name,
                    "include": str(version_dir),
                    "d3d12Header": str(header),
                    "d3d12SdkLayers": str(version_dir / "um" / "d3d12sdklayers.h")
                    if (version_dir / "um" / "d3d12sdklayers.h").is_file() else None,
                })
    found.sort(key=lambda row: tuple(int(p) if p.isdigit() else 0
                                     for p in row["version"].split(".")), reverse=True)
    top = found[0] if found else {}
    return {"ok": bool(found), "candidates": found,
            "path": top.get("d3d12Header"),
            "version": top.get("version"),
            "d3d12Header": top.get("d3d12Header"),
            "d3d12SdkLayers": top.get("d3d12SdkLayers")}


def _jdk_candidates() -> list[Path]:
    out = []
    for env_name in ("DX12_JDK_HOME", "JAVA_HOME"):
        value = os.environ.get(env_name)
        if value:
            out.append(Path(value))
    search_roots = [
        Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Java",
        Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Eclipse Adoptium",
        Path(os.environ.get("LOCALAPPDATA", "")) / "Programs" / "Eclipse Adoptium",
        Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Microsoft",
    ]
    for base in search_roots:
        if base.is_dir():
            for child in sorted(base.glob("jdk-25*"), reverse=True):
                out.append(child)
    return out


def find_jdk() -> dict:
    for home in _jdk_candidates():
        javap = home / "bin" / "javap.exe"
        java = home / "bin" / "java.exe"
        release = home / "release"
        if not (javap.is_file() or java.is_file()):
            continue
        version = ""
        if release.is_file():
            match = re.search(r'JAVA_VERSION="([^"]+)"', release.read_text(encoding="utf-8", errors="replace"))
            if match:
                version = match.group(1)
        java_home = home
        return {"ok": True, "home": str(java_home), "version": version,
                "javap": str(javap) if javap.is_file() else None,
                "javac": str(home / "bin" / "javac.exe") if (home / "bin" / "javac.exe").is_file() else None,
                "java": str(java) if java.is_file() else None}
    on_path = None
    for candidate in ("javap.exe", "javap"):
        for directory in os.environ.get("PATH", "").split(os.pathsep):
            p = Path(directory) / candidate
            if p.is_file():
                on_path = str(p)
                break
        if on_path:
            break
    return {"ok": bool(on_path), "home": None, "version": "", "javap": on_path,
            "javac": None, "java": None}


def find_loom_jar() -> dict:
    gradle_home = Path(os.environ.get("GRADLE_USER_HOME") or (ROOT / ".gradle"))
    mc = gradle_pins().get("minecraft") or "26.4"
    loom = gradle_home / "caches" / "fabric-loom" / mc
    client_only = loom / "minecraft-CLIENT-only.jar"
    client = loom / "minecraft-client.jar"
    info = loom / "mojang_minecraft_info.json"
    return {
        "ok": client_only.is_file() or client.is_file(),
        "minecraft": mc,
        "loomCache": str(loom),
        "clientOnlyJar": str(client_only) if client_only.is_file() else None,
        "clientJar": str(client) if client.is_file() else None,
        "mojangInfo": str(info) if info.is_file() else None,
    }


def detect_oracles() -> dict:
    load_local_env()
    sdk = find_windows_sdk()
    jdk = find_jdk()
    loom = find_loom_jar()
    return {
        "schema": "mc-redstone-dx12/specs-oracles/1",
        "generatedAt": now_ts(),
        "platform": platform.platform(),
        "repoPins": gradle_pins(),
        "oracles": {
            "windows-sdk-d3d12-headers": {"status": "pass" if sdk["ok"] else "missing", **sdk},
            "jdk-javap": {"status": "pass" if jdk["ok"] else "missing", **jdk},
            "loom-remapped-client-jar": {"status": "pass" if loom["ok"] else "missing", **loom},
        },
    }


# ---------------------------------------------------------------------------
# index: fetch pinned upstream refs + build anchors.json
# ---------------------------------------------------------------------------

def _github_snapshot(repo: str) -> dict:
    status, _, info = fetch_json(f"https://api.github.com/repos/{repo}")
    status, _, commits = fetch_json(f"https://api.github.com/repos/{repo}/commits?per_page=1")
    if not commits:
        raise SpecError(EXIT_REFUSED, f"no commits for {repo}")
    sha = commits[0]["sha"]
    date = commits[0]["commit"]["committer"]["date"]
    status, _, tree = fetch_json(f"https://api.github.com/repos/{repo}/git/trees/{sha}?recursive=1")
    blobs = [row["path"] for row in tree.get("tree", []) if row.get("type") == "blob"]
    return {"repo": repo, "sha": sha, "date": date,
            "defaultBranch": info.get("default_branch"),
            "license": (info.get("license") or {}).get("spdx_id"),
            "blobs": blobs}


def _raw_md(repo: str, sha: str, path: str) -> dict:
    url = f"https://raw.githubusercontent.com/{repo}/{sha}/{path}"
    status, data, _ = fetch(url, limit=2_000_000, retries=2)
    text = data.decode("utf-8", errors="replace")
    title, headings = None, []
    for line in text.splitlines():
        match = re.match(r"^(#{1,3})\s+(.*)", line)
        if not match:
            continue
        level = len(match.group(1))
        value = clean_md(match.group(2))
        if level == 1 and title is None:
            title = value
        elif 2 <= level <= 3 and len(headings) < 10:
            headings.append(value)
    if title is None:
        front = re.search(r"(?m)^title:\s*[\"']?([^\"'\n]+)", text[:4000])
        if front:
            title = clean_md(front.group(1))
    return {"path": path, "url": url, "title": title or Path(path).stem,
            "headings": headings, "sha256": sha256_hex(data)}


def _parallel(items, fn, workers: int = 8):
    with ThreadPoolExecutor(max_workers=workers) as pool:
        return list(pool.map(fn, items))


def _site_url(site_root: str, path: str, suffix: str) -> str:
    rel = path[:-3]  # strip .md
    if rel.endswith("/index"):
        rel = rel[: -len("/index")] + "/"
    return site_root + rel + suffix


def _index_github_markdown(repo: str, snapshot: dict, include_prefixes: tuple,
                           site_root: str, site_suffix: str) -> dict:
    paths = sorted(p for p in snapshot["blobs"]
                   if p.endswith(".md") and p.startswith(include_prefixes))
    rows = _parallel(paths, lambda p: _raw_md(repo, snapshot["sha"], p))
    documents = []
    for row in rows:
        documents.append({
            "path": row["path"],
            "title": row["title"],
            "url": _site_url(site_root, row["path"], site_suffix),
            "provenance": row["url"],
            "headings": row["headings"],
        })
    return {"ref": snapshot["sha"], "refDate": snapshot["date"],
            "documents": documents, "documentCount": len(documents)}


ROW_RE = re.compile(r'<a[^>]+href="([^"]+\.html)#([^"]+)"[^>]*>(.*?)</a>', re.S)


def _index_java_toc(base: str, spec_name: str) -> dict:
    status, data, _ = fetch(base + "index.html")
    text = data.decode("utf-8", errors="replace")
    rows = ROW_RE.findall(text)
    by_file: dict[str, dict] = {}
    for file_name, anchor, label in rows:
        title = textify(label)
        if not title:
            continue
        chapter = int(re.search(r"-(\d+)\.html$", file_name).group(1)) if re.search(r"-(\d+)\.html$", file_name) else 0
        doc = by_file.setdefault(file_name, {
            "url": base + file_name,
            "title": f"{spec_name} chapter {chapter}",
            "anchors": [],
        })
        doc["anchors"].append({"id": anchor, "text": title})
    documents = []
    for file_name in sorted(by_file, key=lambda f: (int(re.search(r"-(\d+)\.html$", f).group(1))
                                                    if re.search(r"-(\d+)\.html$", f) else 0, f)):
        doc = by_file[file_name]
        doc["anchors"].sort(key=lambda row: row["id"])
        documents.append(doc)
    return {"sha256": sha256_hex(data), "fetchedAt": now_ts(),
            "documents": documents,
            "documentCount": len(documents),
            "anchorCount": sum(len(d["anchors"]) for d in documents)}


HEADING_RE = re.compile(r"<h([2-4])[^>]*\bid=\"([^\"]+)\"[^>]*>(.*?)</h\1>", re.S | re.I)


def _index_jni() -> dict:
    pages = ["index.html", "intro.html", "design.html", "functions.html", "invocation.html", "types.html"]
    documents = []
    hashes = []
    for page in pages:
        status, data, _ = fetch(JNI_BASE + page)
        text = data.decode("utf-8", errors="replace")
        hashes.append(sha256_hex(data))
        title_match = re.search(r"<title>(.*?)</title>", text, re.S | re.I)
        page_title = textify(title_match.group(1)) if title_match else page
        anchors = []
        for _level, anchor_id, label in HEADING_RE.findall(text):
            value = textify(label)
            if value:
                anchors.append({"id": anchor_id, "text": value})
        documents.append({"url": JNI_BASE + page, "title": page_title, "anchors": anchors})
    return {"sha256": sha256_hex("".join(hashes).encode("ascii")), "fetchedAt": now_ts(),
            "documents": documents, "documentCount": len(documents),
            "anchorCount": sum(len(d["anchors"]) for d in documents)}


def _walk_learn_toc(items, base: str) -> list[dict]:
    rows = []
    for item in items or []:
        title = item.get("toc_title") or item.get("title")
        href = item.get("href") or ""
        if title and href:
            if href.startswith("http"):
                url = href
            elif href.startswith("/"):
                url = "https://learn.microsoft.com" + href
            else:
                url = base + href
            rows.append({"title": textify(title), "url": url})
        for key in ("children", "items"):
            rows.extend(_walk_learn_toc(item.get(key), base))
    return rows


def _index_learn_toc() -> dict:
    status, data, headers = fetch(LEARN_D3D12_TOC)
    try:
        payload = json.loads(data)
    except json.JSONDecodeError as exc:
        raise SpecError(EXIT_REFUSED, "learn TOC is not valid JSON", str(exc))
    base = "https://learn.microsoft.com/en-us/windows/win32/direct3d12/"
    rows = _walk_learn_toc(payload.get("items") if isinstance(payload, dict) else payload, base)
    seen, documents = set(), []
    for row in rows:
        key = (row["title"], row["url"])
        if key in seen:
            continue
        seen.add(key)
        documents.append(row)
    return {"sha256": sha256_hex(data), "fetchedAt": now_ts(),
            "documents": documents, "documentCount": len(documents)}


def _pin_minecraft(repo_pins: dict, sources_pins: dict) -> None:
    status, manifest_data, manifest = fetch_json(MOJANG_MANIFEST)
    entry = next((v for v in manifest.get("versions", []) if v.get("id") == repo_pins["minecraft"]), None)
    if not entry:
        raise SpecError(EXIT_FAIL, f"Minecraft {repo_pins['minecraft']} not in the Mojang manifest")
    status, version_data, version_json = fetch_json(entry["url"], limit=4_000_000)
    actual_sha1 = hashlib.sha1(version_data).hexdigest()
    if actual_sha1 != entry.get("sha1"):
        raise SpecError(EXIT_FAIL, "Mojang version JSON sha1 mismatch",
                        {"expected": entry.get("sha1"), "actual": actual_sha1})
    java_major = ((version_json.get("javaVersion") or {}).get("majorVersion"))
    client = (version_json.get("downloads") or {}).get("client") or {}
    sources_pins.update({
        "minecraft-version-manifest": {
            "sha256": sha256_hex(manifest_data),
            "fetchedAt": now_ts(),
            "latest": manifest.get("latest"),
            "versionCount": len(manifest.get("versions", [])),
        },
        "minecraft-26-4-version": {
            "url": entry["url"],
            "sha1": entry.get("sha1"),
            "sha256": sha256_hex(version_data),
            "fetchedAt": now_ts(),
            "releaseTime": entry.get("releaseTime"),
            "type": entry.get("type"),
            "javaMajor": java_major,
            "clientJar": {"url": client.get("url"), "sha1": client.get("sha1"),
                          "size": client.get("size")},
        },
    })
    repo_pins["maven"] = {
        "id": version_json.get("id"),
        "releaseTime": version_json.get("releaseTime"),
        "mainClass": version_json.get("mainClass"),
        "assetIndex": (version_json.get("assetIndex") or {}).get("id"),
        "hasClientMappings": "client_mappings" in (version_json.get("downloads") or {}),
        "javaMajor": java_major,
        "clientJarSha1": client.get("sha1"),
    }


def _pin_fabric(repo_pins: dict, sources_pins: dict) -> None:
    status, loader_data, loaders = fetch_json(f"{FABRIC_META}/loader")
    status, game_data, games = fetch_json(f"{FABRIC_META}/game")
    game = next((g for g in games if g.get("version") == repo_pins["minecraft"]), None)
    if not game:
        raise SpecError(EXIT_FAIL, f"Minecraft {repo_pins['minecraft']} not in the Fabric game list")
    status, for_game_data, for_game = fetch_json(f"{FABRIC_META}/loader/{repo_pins['minecraft']}")
    pinned_loader = next((row for row in for_game if (row.get("loader") or {}).get("version")
                          == repo_pins["fabricLoader"]), None)
    if not pinned_loader:
        raise SpecError(EXIT_FAIL,
                        f"pinned Fabric loader {repo_pins['fabricLoader']} not offered for {repo_pins['minecraft']}")
    upstream_api = ""
    try:
        status, maven_data, _ = fetch(FABRIC_API_MAVEN)
        match = re.search(r"<release>([^<]+)</release>", maven_data.decode("utf-8", errors="replace"))
        upstream_api = match.group(1) if match else ""
    except SpecError:
        upstream_api = ""
    sources_pins["fabric-meta"] = {
        "sha256": sha256_hex(loader_data + game_data + for_game_data),
        "fetchedAt": now_ts(),
        "game": {"version": game.get("version"), "stable": game.get("stable")},
        "pinnedLoader": {"version": repo_pins["fabricLoader"],
                         "stable": (pinned_loader.get("loader") or {}).get("stable"),
                         "maven": (pinned_loader.get("loader") or {}).get("maven")},
        "loaderCount": len(loaders),
    }
    sources_pins["fabric-api-maven"] = {
        "repoPin": repo_pins["fabricApi"],
        "upstreamLatest": upstream_api,
        "fetchedAt": now_ts(),
        "note": "upstream latest is informational; Fabric API upgrades are owner-gated",
    }


def cmd_index(args) -> int:
    load_local_env()
    gradle = gradle_pins()
    pins = {"sources": {}, "maven": {}}
    anchors_sources = {}
    errors = []

    # DirectX-Specs (d3d + DirectSR markdown, pinned commit)
    try:
        snapshot = _github_snapshot(D3D12_REPO)
        rows = _index_github_markdown(D3D12_REPO, snapshot, ("d3d/", "DirectSR/"),
                                      site_root="https://microsoft.github.io/DirectX-Specs/",
                                      site_suffix=".html")
        pins["sources"]["d3d12-spec"] = {"ref": rows["ref"], "refDate": rows["refDate"],
                                         "documentCount": rows["documentCount"],
                                         "repoLicense": snapshot["license"], "fetchedAt": now_ts()}
        anchors_sources["d3d12-spec"] = {"kind": "git-markdown-index", "ref": rows["ref"],
                                         "refDate": rows["refDate"], "documents": rows["documents"],
                                         "documentCount": rows["documentCount"]}
    except SpecError as exc:
        errors.append({"source": "d3d12-spec", "error": exc.message})
    # Fabric docs (pinned commit)
    try:
        snapshot = _github_snapshot(FABRIC_DOCS_REPO)
        rows = _index_github_markdown(FABRIC_DOCS_REPO, snapshot, ("develop/",),
                                      site_root="https://docs.fabricmc.net/",
                                      site_suffix="")
        pins["sources"]["fabric-docs"] = {"ref": rows["ref"], "refDate": rows["refDate"],
                                          "documentCount": rows["documentCount"],
                                          "repoLicense": snapshot["license"], "fetchedAt": now_ts()}
        anchors_sources["fabric-docs"] = {"kind": "git-markdown-index", "ref": rows["ref"],
                                          "refDate": rows["refDate"], "documents": rows["documents"],
                                          "documentCount": rows["documentCount"]}
    except SpecError as exc:
        errors.append({"source": "fabric-docs", "error": exc.message})
    # Java specs (official TOCs; anchors extracted from links)
    try:
        rows = _index_java_toc(JLS_BASE, "JLS")
        pins["sources"]["jls25"] = {"url": JLS_BASE + "index.html", "sha256": rows["sha256"],
                                    "fetchedAt": rows["fetchedAt"],
                                    "documentCount": rows["documentCount"],
                                    "anchorCount": rows["anchorCount"]}
        anchors_sources["jls25"] = {"kind": "html-toc-anchors", "documents": rows["documents"],
                                    "documentCount": rows["documentCount"],
                                    "anchorCount": rows["anchorCount"]}
    except SpecError as exc:
        errors.append({"source": "jls25", "error": exc.message})
    try:
        rows = _index_java_toc(JVMS_BASE, "JVMS")
        pins["sources"]["jvms25"] = {"url": JVMS_BASE + "index.html", "sha256": rows["sha256"],
                                     "fetchedAt": rows["fetchedAt"],
                                     "documentCount": rows["documentCount"],
                                     "anchorCount": rows["anchorCount"]}
        anchors_sources["jvms25"] = {"kind": "html-toc-anchors", "documents": rows["documents"],
                                     "documentCount": rows["documentCount"],
                                     "anchorCount": rows["anchorCount"]}
    except SpecError as exc:
        errors.append({"source": "jvms25", "error": exc.message})
    try:
        rows = _index_jni()
        pins["sources"]["jni25"] = {"url": JNI_BASE + "index.html", "sha256": rows["sha256"],
                                    "fetchedAt": rows["fetchedAt"],
                                    "documentCount": rows["documentCount"],
                                    "anchorCount": rows["anchorCount"]}
        anchors_sources["jni25"] = {"kind": "html-pages-anchors", "documents": rows["documents"],
                                    "documentCount": rows["documentCount"],
                                    "anchorCount": rows["anchorCount"]}
    except SpecError as exc:
        errors.append({"source": "jni25", "error": exc.message})
    # learn D3D12 TOC
    try:
        rows = _index_learn_toc()
        pins["sources"]["learn-d3d12-toc"] = {"sha256": rows["sha256"],
                                              "fetchedAt": rows["fetchedAt"],
                                              "documentCount": rows["documentCount"]}
        anchors_sources["learn-d3d12-toc"] = {"kind": "learn-toc-json",
                                              "documents": rows["documents"],
                                              "documentCount": rows["documentCount"]}
    except SpecError as exc:
        errors.append({"source": "learn-d3d12-toc", "error": exc.message})
    # Machine data: Minecraft + Fabric
    try:
        repoPins = {**gradle}
        _pin_minecraft(repoPins, pins["sources"])
        pins["maven"] = dict(repoPins.get("maven") or {})
        repoPins["javaMajor"] = pins["maven"]["javaMajor"]
        repoPins["minecraftVersionJsonSha1"] = pins["sources"]["minecraft-26-4-version"]["sha1"]
        repoPins["minecraftClientJarSha1"] = pins["maven"]["clientJarSha1"]
    except SpecError as exc:
        errors.append({"source": "minecraft", "error": exc.message})
        repoPins = {**gradle, "javaMajor": 25}
    try:
        _pin_fabric(repoPins, pins["sources"])
    except SpecError as exc:
        errors.append({"source": "fabric", "error": exc.message})

    sources = {
        "schema": SOURCES_SCHEMA,
        "generatedAt": now_ts(),
        "title": "Pinned spec/reference sources for mc-redstone-dx12",
        "note": "Generated by scripts/specs.py index; metadata is curated in that script. "
                "Only URLs/titles/section anchors are indexed - no spec text is vendored.",
        "repoPins": repoPins,
        "rules": {
            "authorityOrder": ["local-oracle", "pinned-machine-data", "canonical-spec", "human-doc"],
            "rule": "A local machine-readable oracle (header, javap, remapped jar, debug layer) outranks "
                    "any prose. Pinned machine data outranks docs. A canonical spec outranks memory. "
                    "Human/community docs explain, never define.",
            "run": "python scripts/specs.py find \"<topic>\" | verify | decl <symbol>",
        },
        "sources": DEFAULT_SOURCES,
        "oracles": DEFAULT_ORACLES,
        "pins": pins,
        "indexErrors": errors,
    }
    write_json_atomic(SOURCES_PATH, sources)
    anchors = {
        "schema": ANCHORS_SCHEMA,
        "generatedAt": now_ts(),
        "note": "Generated by `python scripts/specs.py index`. URLs, page titles and section anchor "
                "labels only; no specification text is reproduced. Re-run index to refresh.",
        "sources": anchors_sources,
    }
    write_json_atomic(ANCHORS_PATH, anchors, compact=True)
    summary = {
        "ok": not errors,
        "sourcesPath": rel(SOURCES_PATH),
        "anchorsPath": rel(ANCHORS_PATH),
        "indexed": {sid: {"documents": row.get("documentCount"),
                          "anchors": row.get("anchorCount", 0),
                          "ref": row.get("ref") or row.get("sha256", "")[:12]}
                    for sid, row in sorted(anchors_sources.items())},
        "errors": errors,
        "summary": (f"indexed {len(anchors_sources)} source(s), "
                    f"{sum(r.get('documentCount') or 0 for r in anchors_sources.values())} document(s), "
                    f"{sum(r.get('anchorCount') or 0 for r in anchors_sources.values())} anchor(s), "
                    f"errors={len(errors)}"),
    }
    emit(args, summary)
    return EXIT_OK if not errors else EXIT_FAIL


# ---------------------------------------------------------------------------
# verify
# ---------------------------------------------------------------------------

def verify_local() -> tuple[list[dict], list[dict]]:
    checks, errors = [], []

    def add(check_id, status, detail, hint=""):
        row = {"id": check_id, "status": status, "detail": detail, "hint": hint}
        checks.append(row)
        if status == "fail":
            errors.append(row)

    sources = read_json(SOURCES_PATH, {})
    if sources.get("schema") != SOURCES_SCHEMA:
        add("specs.schema", "fail", f"sources.json schema {sources.get('schema')!r} != {SOURCES_SCHEMA}",
            "run python scripts/specs.py index --json")
    else:
        add("specs.schema", "pass", "sources.json schema valid")
    ids = {row.get("id") for row in sources.get("sources", []) if isinstance(row, dict)}
    missing = [sid for sid in REQUIRED_SOURCE_IDS if sid not in ids]
    add("specs.sources", "fail" if missing else "pass",
        "missing source ids: " + ", ".join(missing) if missing else f"{len(ids)} source entries")
    oracle_ids = {row.get("id") for row in sources.get("oracles", []) if isinstance(row, dict)}
    missing_oracles = [oid for oid in REQUIRED_ORACLE_IDS if oid not in oracle_ids]
    add("specs.oracles", "fail" if missing_oracles else "pass",
        "missing oracle ids: " + ", ".join(missing_oracles) if missing_oracles
        else f"{len(oracle_ids)} oracle entries")

    gradle = gradle_pins()
    repo_pins = sources.get("repoPins") or {}
    drift = []
    for key in ("minecraft", "fabricLoader", "fabricApi"):
        if str(repo_pins.get(key)) != str(gradle.get(key)):
            drift.append(f"{key}: registry={repo_pins.get(key)!r} gradle={gradle.get(key)!r}")
    if int(repo_pins.get("javaMajor") or 0) != 25:
        drift.append(f"javaMajor: {repo_pins.get('javaMajor')!r} != 25")
    add("specs.repo_pins", "fail" if drift else "pass",
        "; ".join(drift) if drift else
        f"minecraft={gradle['minecraft']} loader={gradle['fabricLoader']} api={gradle['fabricApi']} java=25",
        "re-run python scripts/specs.py index --json after an intentional version change")

    anchors = read_json(ANCHORS_PATH, {})
    anchor_ids = set((anchors.get("sources") or {}).keys())
    unknown = sorted(anchor_ids - ids)
    add("specs.anchors", "fail" if unknown or anchors.get("schema") != ANCHORS_SCHEMA else "pass",
        ("unknown anchor source ids: " + ", ".join(unknown)) if unknown
        else (f"{len(anchor_ids)} indexed source(s), "
              f"{sum(v.get('documentCount') or 0 for v in (anchors.get('sources') or {}).values())} docs"),
        "run python scripts/specs.py index --json")
    if sources.get("indexErrors"):
        add("specs.index_errors", "warn",
            f"{len(sources['indexErrors'])} source(s) failed during the last index",
            "re-run python scripts/specs.py index --json")

    machine = detect_oracles()
    sdk = machine["oracles"]["windows-sdk-d3d12-headers"]
    add("specs.oracle.windows-sdk", "pass" if sdk["status"] == "pass" else "warn",
        sdk.get("path") or "d3d12.h not found (Windows SDK missing)",
        "install the Windows SDK or set ProgramFiles(x86)")
    jdk = machine["oracles"]["jdk-javap"]
    jdk_ok = jdk["status"] == "pass" and bool(jdk.get("javap"))
    add("specs.oracle.javap", "pass" if jdk_ok else "warn",
        f"{jdk.get('javap')} (version={jdk.get('version') or '?'})" if jdk_ok else "javap not found",
        "set DX12_JDK_HOME / JAVA_HOME")
    loom = machine["oracles"]["loom-remapped-client-jar"]
    add("specs.oracle.loom-jar", "pass" if loom["status"] == "pass" else "warn",
        loom.get("clientOnlyJar") or loom.get("clientJar") or "Loom cache not built yet",
        "run a java-mod build once to populate the Loom cache")
    for path, label in ((GUIDE_PATH, "docs/SPECS.md"), (ANCHORS_PATH, "docs/specs/anchors.json")):
        add("specs.file." + label.replace("/", ".").replace(".json", ""),
            "pass" if path.exists() else "fail", rel(path), "restore from the repo")
    return checks, errors


def verify_online(sources: dict) -> list[dict]:
    checks = []
    pins = sources.get("pins") or {}
    src_pins = pins.get("sources") or {}

    def add(check_id, status, detail, hint=""):
        checks.append({"id": check_id, "status": status, "detail": detail, "hint": hint})

    # DirectX-Specs / Fabric docs: recorded ref still exists; HEAD may have advanced (warn).
    for source_id, repo, key in (("d3d12-spec", D3D12_REPO, "ref"),
                                 ("fabric-docs", FABRIC_DOCS_REPO, "ref")):
        pin = src_pins.get(source_id) or {}
        ref = pin.get("ref")
        if not ref:
            add(f"specs.online.{source_id}", "fail", "no pinned ref recorded", "run specs.py index")
            continue
        try:
            status, _, _ = fetch_json(f"https://api.github.com/repos/{repo}/git/trees/{ref}?recursive=1")
            status, _, head = fetch_json(f"https://api.github.com/repos/{repo}/commits?per_page=1")
            head_sha = head[0]["sha"] if head else ""
            if head_sha == ref:
                add(f"specs.online.{source_id}", "pass", f"{repo}@{ref[:12]} is upstream HEAD")
            else:
                add(f"specs.online.{source_id}", "warn",
                    f"{repo} pinned at {ref[:12]}, upstream HEAD {head_sha[:12]} (pinned index is stable)",
                    "run python scripts/specs.py index --json to re-pin intentionally")
        except SpecError as exc:
            add(f"specs.online.{source_id}", "fail", exc.message, "check network / registry ref")
    # Minecraft version JSON sha1
    mc = src_pins.get("minecraft-26-4-version") or {}
    if mc.get("url") and mc.get("sha1"):
        try:
            status, data, _ = fetch(mc["url"], limit=4_000_000)
            actual = hashlib.sha1(data).hexdigest()
            add("specs.online.minecraft_version_json", "pass" if actual == mc["sha1"] else "fail",
                f"26.4 version JSON sha1 {'matches' if actual == mc['sha1'] else 'MISMATCH'}")
        except SpecError as exc:
            add("specs.online.minecraft_version_json", "fail", exc.message)
    # Fabric loader pin still offered for the pinned game
    try:
        pins_meta = src_pins.get("fabric-meta") or {}
        loader = (pins_meta.get("pinnedLoader") or {}).get("version")
        game = (pins_meta.get("game") or {}).get("version")
        if loader and game:
            status, _, rows = fetch_json(f"{FABRIC_META}/loader/{game}")
            offered = any((row.get("loader") or {}).get("version") == loader for row in rows)
            add("specs.online.fabric_loader", "pass" if offered else "fail",
                f"loader {loader} for MC {game} {'offered' if offered else 'NOT offered'}")
    except SpecError as exc:
        add("specs.online.fabric_loader", "fail", exc.message)
    # learn TOC hash drift
    toc = src_pins.get("learn-d3d12-toc") or {}
    if toc.get("sha256"):
        try:
            status, data, _ = fetch(LEARN_D3D12_TOC)
            actual = sha256_hex(data)
            add("specs.online.learn_toc", "pass" if actual == toc["sha256"] else "warn",
                "learn TOC unchanged" if actual == toc["sha256"]
                else "learn TOC changed upstream; re-index if titles/URLs matter",
                "run python scripts/specs.py index --json")
        except SpecError as exc:
            add("specs.online.learn_toc", "warn", exc.message)
    return checks


def cmd_verify(args) -> int:
    load_local_env()
    checks, errors = verify_local()
    if getattr(args, "online", False):
        try:
            sources = read_json(SOURCES_PATH, {})
            checks.extend(verify_online(sources))
        except SpecError as exc:
            checks.append({"id": "specs.online", "status": "fail", "detail": exc.message})
    fails = [c for c in checks if c["status"] == "fail"]
    warns = [c for c in checks if c["status"] == "warn"]
    data = {"ok": not fails, "checks": checks, "fail": len(fails), "warn": len(warns),
            "summary": f"specs verify: {len(checks)} checks, {len(fails)} fail, {len(warns)} warn"}
    emit(args, data)
    return EXIT_OK if not fails else EXIT_FAIL


# ---------------------------------------------------------------------------
# find / show / oracles / decl
# ---------------------------------------------------------------------------

def _search_rows() -> list[dict]:
    sources = read_json(SOURCES_PATH, {}).get("sources", [])
    oracles = read_json(SOURCES_PATH, {}).get("oracles", [])
    anchors = read_json(ANCHORS_PATH, {}).get("sources", {})
    rows = []
    for row in sources:
        rows.append({"kind": "source", "id": row.get("id"), "title": row.get("title"),
                     "url": row.get("url"), "text": " ".join(
                         str(x) for x in [row.get("id"), row.get("title")]
                         + list(row.get("useFor") or []) + list(row.get("notFor") or [])
                         + list(row.get("tags") or []) + [row.get("notes") or ""]),
                     "useFor": row.get("useFor") or [], "notes": row.get("notes") or ""})
    for row in oracles:
        rows.append({"kind": "oracle", "id": row.get("id"), "title": row.get("title"),
                     "url": row.get("discovery"), "text": " ".join(
                         str(x) for x in [row.get("id"), row.get("title")]
                         + list(row.get("useFor") or []) + list(row.get("tags") or [])
                         + [row.get("notes") or ""]),
                     "useFor": row.get("useFor") or [], "notes": row.get("notes") or ""})
    for source_id, data in anchors.items():
        for document in data.get("documents") or []:
            anchors_text = " ".join(f"{a.get('id')} {a.get('text')}" for a in document.get("anchors") or [])
            rows.append({"kind": "document", "id": source_id, "title": document.get("title"),
                         "url": document.get("url"),
                         "text": " ".join([source_id, document.get("title") or "",
                                           document.get("path") or "", anchors_text]),
                         "anchors": document.get("anchors") or [],
                         "path": document.get("path") or ""})
    # individual anchors are searched through their document row; also expose direct anchor hits
    for source_id, data in anchors.items():
        for document in data.get("documents") or []:
            for anchor in document.get("anchors") or []:
                rows.append({"kind": "anchor", "id": source_id,
                             "title": f"{document.get('title')} - {anchor.get('text')}",
                             "url": f"{document.get('url')}#{anchor.get('id')}",
                             "text": f"{document.get('title')} {anchor.get('text')} {anchor.get('id')}",
                             "anchors": [], "path": document.get("path") or ""})
    return rows


def cmd_find(args) -> int:
    query = " ".join(args.query).strip().lower()
    if not query:
        raise SpecError(EXIT_REFUSED, "empty query")
    rows = _search_rows()
    terms = [t for t in re.split(r"\s+", query) if t]
    scored = []
    for row in rows:
        blob = row["text"].lower()
        score = 0
        if query == (row["id"] or "").lower():
            score += 100
        if query in (row["title"] or "").lower():
            score += 40
        for term in terms:
            if term in (row["id"] or "").lower():
                score += 20
            if term in (row["title"] or "").lower():
                score += 10
            if term in blob:
                score += 3
        if score:
            scored.append((score, row))
    scored.sort(key=lambda pair: (-pair[0], pair[1]["id"] or "", pair[1]["title"] or ""))
    limit = args.limit or 12
    results = []
    for score, row in scored[:limit]:
        item = {"kind": row["kind"], "id": row["id"], "title": row["title"],
                "url": row["url"], "score": score}
        if row.get("useFor"):
            item["useFor"] = row["useFor"][:4]
        if row.get("notes"):
            item["note"] = row["notes"][:300]
        if row.get("path"):
            item["path"] = row["path"]
        results.append(item)
    matched_anchors = sum(1 for s, r in scored if r["kind"] == "anchor")
    data = {"ok": True, "query": query, "results": results,
            "matches": len(scored), "anchorMatches": matched_anchors,
            "summary": f"{len(scored)} match(es) for {query!r}; top: "
                       + (results[0]["id"] + " / " + str(results[0]["title"])[:80] if results else "none")}
    emit(args, data)
    return EXIT_OK


def cmd_show(args) -> int:
    sources = read_json(SOURCES_PATH, {})
    for kind in ("sources", "oracles"):
        for row in sources.get(kind, []):
            if row.get("id") == args.id:
                pins = (sources.get("pins", {}).get("sources", {}) or {}).get(args.id, {})
                data = {"ok": True, "kind": kind.rstrip("s"), **row, "pin": pins,
                        "summary": f"{row.get('id')}: {row.get('title')}"}
                emit(args, data)
                return EXIT_OK
    raise SpecError(EXIT_REFUSED, f"unknown source/oracle id: {args.id}",
                    {"hint": "python scripts/specs.py find \"<topic>\""})


def cmd_oracles(args) -> int:
    data = detect_oracles()
    data["summary"] = ("oracles: sdk=" + str(data["oracles"]["windows-sdk-d3d12-headers"]["status"])
                       + " javap=" + str(data["oracles"]["jdk-javap"]["status"])
                       + " loom=" + str(data["oracles"]["loom-remapped-client-jar"]["status"]))
    emit(args, data)
    return EXIT_OK


def _find_header(symbol: str, explicit: str) -> tuple[str, str]:
    if explicit:
        path = Path(explicit)
        if not path.is_file():
            raise SpecError(EXIT_REFUSED, f"header not found: {explicit}")
        return str(path), path.read_text(encoding="utf-8", errors="replace")
    machine = detect_oracles()
    sdk = machine["oracles"]["windows-sdk-d3d12-headers"]
    header = sdk.get("d3d12Header") or sdk.get("path")
    if sdk.get("status") != "pass" or not header:
        raise SpecError(EXIT_REFUSED,
                        "no installed d3d12.h found; install the Windows SDK or pass --header",
                        {"hint": "python scripts/specs.py oracles --json"})
    path = header
    return path, Path(path).read_text(encoding="utf-8", errors="replace")


def _enclosing_block(text: str, index: int, keyword: str) -> tuple[int, int] | None:
    start = text.rfind(keyword, 0, index)
    if start < 0 or index - start > 60_000:
        return None
    open_brace = text.find("{", start, index + 2000)
    if open_brace < 0:
        return None
    depth = 0
    for pos in range(open_brace, min(len(text), open_brace + 200_000)):
        char = text[pos]
        if char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                end = pos + 1
                while end < len(text) and text[end] in ";\r\n \t":
                    end += 1
                if start < index < end:
                    return start, min(end, start + 20_000)
                return None
    return None


def _find_headers(explicit: str) -> list[tuple[str, str]]:
    if explicit:
        path = Path(explicit)
        if not path.is_file():
            raise SpecError(EXIT_REFUSED, f"header not found: {explicit}")
        return [(str(path), path.read_text(encoding="utf-8", errors="replace"))]
    machine = detect_oracles()
    sdk = machine["oracles"]["windows-sdk-d3d12-headers"]
    candidates = [p for p in (sdk.get("d3d12Header"), sdk.get("d3d12SdkLayers")) if p]
    if sdk.get("status") != "pass" or not candidates:
        raise SpecError(EXIT_REFUSED,
                        "no installed d3d12.h found; install the Windows SDK or pass --header",
                        {"hint": "python scripts/specs.py oracles --json"})
    return [(p, Path(p).read_text(encoding="utf-8", errors="replace")) for p in candidates]


def cmd_decl(args) -> int:
    symbol = args.symbol
    if not re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", symbol):
        raise SpecError(EXIT_REFUSED, f"not a C identifier: {symbol!r}")
    headers = _find_headers(getattr(args, "header", "") or "")
    header, text, matches = headers[0][0], headers[0][1], []
    for header, text in headers:
        found = []
        for match in re.finditer(r"\b" + re.escape(symbol) + r"\b", text):
            index = match.start()
            spaces = {kind: _enclosing_block(text, index, kind)
                      for kind in ("typedef enum", "typedef struct", "enum ", "struct ")}
            chosen = None
            for kind_name, block in spaces.items():
                if block and (chosen is None or block[0] < chosen[0]):
                    chosen = block
            if chosen:
                block_text = text[chosen[0]:chosen[1]]
                block_type = ("enum" if "enum" in block_text[:400]
                              else ("struct" if "struct" in block_text[:400] else "declaration"))
                found.append({"kind": block_type, "offset": chosen[0],
                              "context": block_text[:12_000].strip()})
            else:
                line = text.count("\n", 0, index)
                lines = text.splitlines()
                context = "\n".join(lines[max(0, line - 2):line + 3])
                found.append({"kind": "line", "offset": index, "context": context.strip()})
        if found:
            matches = found
            break
    data = {"ok": bool(matches), "symbol": symbol, "header": header,
            "matches": matches[:6], "matchCount": len(matches),
            "summary": (f"{symbol}: {len(matches)} match(es) in {Path(header).name}" if matches
                        else f"{symbol}: not found in the installed D3D12 headers")}
    emit(args, data)
    return EXIT_OK if matches else EXIT_FAIL


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def emit(args, data: dict) -> None:
    if getattr(args, "json", False):
        print(json.dumps(data, indent=2, ensure_ascii=True))
    else:
        print(data.get("summary") or json.dumps(data, indent=2, ensure_ascii=False))


def build_parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--json", action="store_true", default=argparse.SUPPRESS)
    parser = argparse.ArgumentParser(prog="specs", parents=[common],
                                     description="Pinned machine-readable spec references.")
    parser.add_argument("--version", action="version", version=f"specs {VERSION}")
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("index", parents=[common], help="ONLINE: re-pin upstream refs and rebuild anchors")
    p.set_defaults(func=cmd_index)
    p = sub.add_parser("verify", parents=[common], help="validate registry, repo pins and local oracles")
    p.add_argument("--online", action="store_true", help="also re-check upstream refs/hashes")
    p.set_defaults(func=cmd_verify)
    p = sub.add_parser("find", parents=[common], help="search sources, oracles, documents and anchors")
    p.add_argument("query", nargs="+")
    p.add_argument("--limit", type=int, default=12)
    p.set_defaults(func=cmd_find)
    p = sub.add_parser("show", parents=[common], help="show one source or oracle")
    p.add_argument("id")
    p.set_defaults(func=cmd_show)
    p = sub.add_parser("oracles", parents=[common], help="detect local machine oracles")
    p.set_defaults(func=cmd_oracles)
    p = sub.add_parser("decl", parents=[common], help="print the installed d3d12.h enum/struct block")
    p.add_argument("symbol")
    p.add_argument("--header", default="")
    p.set_defaults(func=cmd_decl)
    return parser


def main(argv=None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass
    parser = build_parser()
    args = parser.parse_args(argv)
    if not hasattr(args, "json"):
        args.json = False
    try:
        return int(args.func(args) or 0)
    except SpecError as exc:
        payload = {"ok": False, "error": exc.message, "code": exc.code, "detail": exc.detail}
        print(json.dumps(payload, indent=2, ensure_ascii=True) if args.json
              else f"specs: {exc.message}", file=sys.stdout if args.json else sys.stderr)
        return exc.code
    except KeyboardInterrupt:
        return EXIT_REFUSED
    except Exception as exc:  # noqa: BLE001 - CLI boundary
        payload = {"ok": False, "error": f"{type(exc).__name__}: {exc}", "code": 1}
        print(json.dumps(payload, indent=2, ensure_ascii=True) if args.json
              else f"specs: {type(exc).__name__}: {exc}", file=sys.stdout if args.json else sys.stderr)
        return EXIT_FAIL


if __name__ == "__main__":
    raise SystemExit(main())
