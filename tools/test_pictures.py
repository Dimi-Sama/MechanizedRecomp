"""Run with python -m unittest discover -s tools."""
import unittest

from pictures import sections


class PictureLog(unittest.TestCase):
    def test_only_the_marked_interval_counts(self):
        log = """slow picture at 1.21s: 50.00 ms, idle 1.0
start_street: 2.000 s, 9 pictures
slow picture at 2.11s: 25.00 ms, idle 0.1; 1 waits for new pipelines in 0.5 ms
slow picture at 2.35s: 35.01 ms, idle 1.0; 2 new SPU regions in 7.0 ms
end_street: 2.500 s, 29 pictures
slow picture at 2.55s: 45 ms, idle 1.0"""
        self.assertEqual(list(sections(log.splitlines())), [("street", 40.0, [(25.0, False), (35.01, True)])])

    def test_missing_markers_and_stalled_runs(self):
        start = "start_a: 1.0 s, 10 pictures"
        end = "end_a: 2.0 s, 10 pictures"
        for lines in [[start], [end], [start, start], [start, end]]:
            with self.assertRaises(ValueError):
                list(sections(lines))
