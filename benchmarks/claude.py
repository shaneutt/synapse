"""Optional provider adapter. Invoke with a pinned Claude Code executable as argv[1]."""

import json
import os
import subprocess
import sys


def main():
    request = json.load(sys.stdin)
    result = subprocess.run(
        [
            sys.argv[1], "--print", "--model", request["model"], "--output-format", "json",
            "--tools", "", "--safe-mode", "--strict-mcp-config", "--disable-slash-commands",
            "--no-session-persistence", "--system-prompt", "Return only the requested source code.",
        ],
        input=request["prompt"].encode(), stdout=subprocess.PIPE, check=True,
        env={**os.environ, "CLAUDE_CODE_MAX_OUTPUT_TOKENS": str(request["max_output_tokens"])},
    )
    answer = json.loads(result.stdout)
    if answer["is_error"] or list(answer["modelUsage"]) != [request["model"]]:
        raise SystemExit("provider unavailable or model mismatch")
    usage = answer["usage"]
    # Include cached input in the token allowance. Dollar cost is a CLI estimate.
    tokens = usage["input_tokens"] + usage.get("cache_creation_input_tokens", 0) + usage.get("cache_read_input_tokens", 0)
    cost = answer.get("total_cost_usd")
    print(json.dumps({
        "text": answer["result"], "model": request["model"],
        "input_tokens": tokens, "output_tokens": usage["output_tokens"],
        "cost_microusd": None if cost is None else round(cost * 1_000_000),
    }))


if __name__ == "__main__":
    main()
