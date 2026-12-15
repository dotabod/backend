import unittest

from src.queue_result import queue_result_error


class QueueResultTest(unittest.TestCase):
    def test_draft_has_names_without_heroes(self):
        draft = {"is_draft": True, "draft_player_order": [None, "Player"]}
        self.assertIsNone(queue_result_error(draft, only_draft=True))
        self.assertEqual(queue_result_error(draft), "No heroes detected")

    def test_empty_or_rejected_draft_fails(self):
        for draft in ({"is_draft": True, "draft_player_order": [None, " "]},
                      {"is_draft": False, "draft_player_order": ["Player"]}):
            self.assertEqual(queue_result_error(draft, only_draft=True), "No draft names detected")

    def test_explicit_errors_win_over_partial_results(self):
        result = {"error": "decode failed", "players": [{}]}
        self.assertEqual(queue_result_error(result), "decode failed")
        self.assertIsNone(queue_result_error({"players": [{}]}))
        self.assertIsNotNone(queue_result_error(None))
