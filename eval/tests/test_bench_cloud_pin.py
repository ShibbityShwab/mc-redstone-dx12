import unittest
from pathlib import Path


REPO = Path(__file__).resolve().parents[2]
BENCH = REPO / "scripts" / "bench.ps1"


class BenchCloudPinContract(unittest.TestCase):
    """MC 26.4 reads cloudStatus, not the legacy renderClouds key.

    The benchmark must pin the real option, restore existing values, and remove the key
    if it was originally absent. Regression here silently lets pack clouds into captures.
    """

    @classmethod
    def setUpClass(cls):
        cls.text = BENCH.read_text(encoding="utf-8")

    def test_pins_real_cloud_status_and_legacy_keys(self):
        self.assertIn(
            "@('renderClouds', 'cloudStatus', 'cloudRange')",
            self.text,
            "cloud pin save list must include the MC 26.4 cloudStatus key",
        )
        self.assertIn(
            "Set-KeyFile $opt 'cloudStatus' '\"false\"' ':'",
            self.text,
            "benchmark must pin cloudStatus off during captures",
        )
        self.assertIn("Set-KeyFile $opt 'renderClouds' '\"false\"' ':'", self.text)
        self.assertIn("Set-KeyFile $opt 'cloudRange' '64' ':'", self.text)

    def test_restores_or_removes_cloud_keys(self):
        self.assertIn("function Remove-KeyFile", self.text)
        self.assertIn("else { $cloudSaved[$cloudKey] = $null }", self.text)
        self.assertIn("if ($null -eq $savedValue) { Remove-KeyFile $opt $cloudKey }", self.text)
        self.assertIn("else { Set-KeyFile $opt $cloudKey $savedValue ':' }", self.text)
        self.assertIn("$script:origCloudOptions[$opt] = $cloudSaved", self.text)

    def test_no_cloud_status_pin_on_live_playable_path(self):
        # Live playable launch uses -NoCloudPin and must not acquire the benchmark pin.
        launcher = (REPO / ".eval" / "launch_playable.py")
        if not launcher.exists():
            self.skipTest(".eval launch helper is ignored/not committed")
        self.assertIn('"-NoCloudPin"', launcher.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
