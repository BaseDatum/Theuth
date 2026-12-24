# theuth-sensor: net_watch 1
# arg: rule required * — watch rule name from net_watch, or * for all rules
# arg: min_severity optional low — minimum severity (info, low, medium, high)
"""Network watch sensor reading <data_dir>/netmon/watch.json (design 251 C6, Part C FC4).

when: net_watch.py rule=<name|*> [min_severity=low]

Lane L4-watch-sensor replaces this contract stub with the full Monty implementation.
"""


async def check(state: dict, args: dict) -> dict:
    rule = str(args.get("rule") or "*")
    return {
        "fire": False,
        "payload": "subject=net/" + rule + " events=none count=0",
        "state": state,
        "next": 15,
    }


async def probe(args: dict) -> str | None:
    return None
