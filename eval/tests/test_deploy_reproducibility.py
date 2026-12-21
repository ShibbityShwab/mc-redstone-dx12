import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "scripts" / "deploy-dx12-26.4.ps1"


class DeployReproducibilityTest(unittest.TestCase):
    """Repackaging the same DLL/base jar must yield the same jar bytes across bench launches."""

    def test_created_zip_entries_have_fixed_timestamps(self) -> None:
        source = DEPLOY.read_text(encoding="utf-8")
        self.assertIn("$jarEntryStamp = [DateTimeOffset]::new(2026, 12, 21, 0, 0, 0, [TimeSpan]::Zero)", source)
        self.assertGreaterEqual(source.count(".LastWriteTime = $jarEntryStamp"), 4)
        self.assertIn("$provenanceStamp = $ourDllFile.LastWriteTimeUtc.ToString('yyyy-MM-ddTHH:mm:ssZ')", source)
        self.assertEqual(len(re.findall(r"generatedAtUtc = \$provenanceStamp", source)), 2)
        self.assertNotIn("generatedAtUtc = (Get-Date)", source)


if __name__ == "__main__":
    unittest.main()
