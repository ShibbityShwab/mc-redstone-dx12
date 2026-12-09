#!/usr/bin/env python3
"""Reconstruct the pre-Fix-3 dx12_rt_scene.cpp and print the exact diff.

The Fix-3 change (audit S6) is three small, independent edits. This script applies
them in reverse to a copy of the current file so the rebase footprint can be
stated exactly (the file is being measured by another agent, so the diff must be
trivial to replay).
"""
import pathlib
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
SRC = HERE.parent / "src" / "dx12_rt_scene.cpp"

# (new_text, old_text) pairs applied in reverse
EDITS = [
    # 1) failure counter declaration
    (
        "long long gBuildFrames = 0;     // rtBuildAccelerationStructures 调用次数\n"
        "long long gTlasBuildFailures = 0;  // rebuildTlas 失败次数（S6：失败不再被丢弃，见下方 return）\n",
        "long long gBuildFrames = 0;     // rtBuildAccelerationStructures 调用次数\n",
    ),
    # 2) propagate the rebuildTlas failure
    (
        "    // 3) TLAS\n"
        "    if (gTlasDirty) {\n"
        "        // S6 fix：此前 `rebuildTlas(list4.Get(), err);` 把返回值和错误串一起丢掉，\n"
        "        // 函数仍然 return true —— 于是 TLAS 建失败时 gTlasActive 继续指向**上一份**\n"
        "        // TLAS，新加载的区块静默地从阴影/GI 里消失，没有计数、没有日志。\n"
        "        // 现在：失败时计数 + 首条/每 600 条留痕，并把 false 传回调用方（Java 侧\n"
        "        // dx12RtBuildScene 的失败分支只是计一次 dispatchFail 并跳过本帧 dispatch，\n"
        "        // 不会中断渲染）。\n"
        "        // 回退语义保持不变：gTlasActive 不动（继续用上一份 TLAS），gTlasDirty 也\n"
        "        // 保持 true（下一帧重尝试）——那正是 rebuildTlas 失败路径的既有行为。\n"
        "        if (!rebuildTlas(list4.Get(), err)) {\n"
        "            ++gTlasBuildFailures;\n"
        "            if (gTlasBuildFailures == 1 || (gTlasBuildFailures % 600) == 0) {\n"
        "                diagLogLine(\"rt-shadow TLAS rebuild FAILED #%lld: %s \"\n"
        "                    \"(keeping stale tlasSlot=%d, gTlasDirty stays true)\",\n"
        "                    gTlasBuildFailures, err.c_str(), gTlasActive);\n"
        "            }\n"
        "            return false;\n"
        "        }\n"
        "    }\n",
        "    // 3) TLAS\n"
        "    if (gTlasDirty) {\n"
        "        rebuildTlas(list4.Get(), err);\n"
        "    }\n",
    ),
    # 3) counters in the periodic rt-shadow statistics lines
    (
        "        } else if ((++gBuildFrames % 600) == 0) {\n"
        "            diagLogLine(\"rt-shadow scene: sections=%d built=%d tris=%lld tlasSlot=%d \"\n"
        "                \"tlasFail=%lld\", (int)gSections.size(), builtSections, tris, gTlasActive,\n"
        "                gTlasBuildFailures);\n"
        "        }\n"
        "    } else if ((++gBuildFrames % 600) == 0) {\n"
        "        diagLogLine(\"rt-shadow scene: no TLAS yet (sections=%d, tlasFail=%lld, \"\n"
        "            \"waiting for chunk geometry)\", (int)gSections.size(), gTlasBuildFailures);\n"
        "    }\n",
        "        } else if ((++gBuildFrames % 600) == 0) {\n"
        "            diagLogLine(\"rt-shadow scene: sections=%d built=%d tris=%lld tlasSlot=%d\",\n"
        "                (int)gSections.size(), builtSections, tris, gTlasActive);\n"
        "        }\n"
        "    } else if ((++gBuildFrames % 600) == 0) {\n"
        "        diagLogLine(\"rt-shadow scene: no TLAS yet (sections=%d, waiting for chunk geometry)\",\n"
        "            (int)gSections.size());\n"
        "    }\n",
    ),
]


def main() -> int:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    text = SRC.read_text(encoding="utf-8")
    for i, (new, old) in enumerate(EDITS, 1):
        if text.count(new) != 1:
            raise SystemExit("edit %d: expected exactly one occurrence, found %d"
                             % (i, text.count(new)))
        text = text.replace(new, old)
    with tempfile.TemporaryDirectory() as td:
        td = pathlib.Path(td)
        (td / "a").mkdir()
        (td / "b").mkdir()
        before = td / "a" / "dx12_rt_scene.cpp"
        after = td / "b" / "dx12_rt_scene.cpp"
        before.write_text(text, encoding="utf-8")
        after.write_text(SRC.read_text(encoding="utf-8"), encoding="utf-8")
        print("PRE-EDIT reconstructed: %d lines  CURRENT: %d lines"
              % (len(text.splitlines()), len(after.read_text(encoding='utf-8').splitlines())))
        r = subprocess.run(
            ["git", "diff", "--no-index", "--unified=3", "--no-color",
             str(before), str(after)],
            cwd=str(td), capture_output=True, text=True,
            encoding="utf-8", errors="replace")
        out = r.stdout.replace(str(before), "a/dx12_rt_scene.cpp") \
                       .replace(str(after), "b/dx12_rt_scene.cpp")
        print(out)
        print("added=%d removed=%d" % (
            sum(1 for l in out.splitlines() if l.startswith("+") and not l.startswith("+++")),
            sum(1 for l in out.splitlines() if l.startswith("-") and not l.startswith("---"))))
    return 0


if __name__ == "__main__":
    sys.exit(main())
