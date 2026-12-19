"""One cold llama.cpp call inside the local provider's private namespace."""

import http.client
import json
import resource
import subprocess
import sys
import time
from contextlib import closing


def _request(path, body=None):
    with closing(http.client.HTTPConnection("127.0.0.1", 8080)) as client:
        client.request("POST" if body else "GET", path, body, {"Content-Type": "application/json"})
        response = client.getresponse()
        data = response.read(1048577)
        if len(data) > 1048576:
            raise ValueError("server response exceeds one MiB")
        return response.status, json.loads(data)


def _ready(server):
    # The outer command provider enforces the remaining candidate deadline.
    while server.poll() is None:
        try:
            status, body = _request("/health")
            if status == 200 and body["status"] == "ok":
                return
            if status != 503:
                break
        except ConnectionRefusedError:
            pass
        time.sleep(0.025)
    raise RuntimeError("server unavailable")


def main():
    request = json.load(sys.stdin)
    model = request["model"]
    body = json.dumps({
        "model": model, "max_tokens": request["max_output_tokens"], "stream": False,
        "messages": [
            {"role": "system", "content": "Return only the requested source code."},
            {"role": "user", "content": request["prompt"]},
        ],
    }).encode()
    command = [
        "/llama-server", "--model", "/model.gguf", "--alias", model,
        "--host", "127.0.0.1", "--port", "8080", "--parallel", "1",
        "--n-gpu-layers", "0", "--no-context-shift",
    ]
    started = time.monotonic()
    with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL) as server:
        try:
            _ready(server)
            startup = round((time.monotonic() - started) * 1000)
            status, answer = _request("/v1/chat/completions", body)
            if status != 200 or len(answer["choices"]) != 1:
                raise RuntimeError("expected one completion")
        finally:
            server.kill()

    # A fresh Linux adapter has reaped a single child, the model server.
    print(json.dumps({
        "model": answer["model"], "text": answer["choices"][0]["message"]["content"],
        "input_tokens": answer["usage"]["prompt_tokens"], "output_tokens": answer["usage"]["completion_tokens"],
        "cost_microusd": None, "startup_ms": startup,
        "peak_rss_kib": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
    }))


if __name__ == "__main__":
    main()
