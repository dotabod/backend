"""Validate the detector output for the requested clip phase."""


def queue_result_error(result, only_draft=False):
    if not isinstance(result, dict):
        return "Missing detection result"
    if "error" in result:
        return result["error"] or "Detection failed"
    if only_draft:
        order = result.get("draft_player_order")
        if (result.get("is_draft") is True and isinstance(order, list)
                and any(isinstance(name, str) and name.strip() for name in order)):
            return None
        return "No draft names detected"
    return None if result.get("players") else "No heroes detected"
