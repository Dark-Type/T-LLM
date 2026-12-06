"""Deterministic native Ollama endpoint for the Compose smoke test."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODEL = "qwen3:4b-instruct"
EMBEDDING_MODEL = "qwen3-embedding:0.6b"


class Fixture(BaseHTTPRequestHandler):
    def reply(self, body, status=200):
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        if self.path == "/api/tags":
            self.reply({"models": [{"name": name, "model": name} for name in (MODEL, EMBEDDING_MODEL)]})
        else:
            self.reply({"error": "Unknown fixture endpoint."}, 404)

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/api/embed" and request.get("model") == EMBEDDING_MODEL:
            self.reply({"model": EMBEDDING_MODEL, "embeddings": [[0.6, 0.8] for _ in request["input"]], "prompt_eval_count": 8})
            return
        if self.path != "/api/chat" or request.get("model") != MODEL:
            self.reply({"error": "Expected the native Qwen chat endpoint."}, 400)
            return

        try:
            message = self.clock_response(request)
        except (AssertionError, KeyError, ValueError) as error:
            self.reply({"error": str(error)}, 400)
            return
        self.reply({
            "model": MODEL, "created_at": "2026-01-01T00:00:00Z",
            "done": True, "done_reason": "stop", "message": message,
            "prompt_eval_count": 32, "eval_count": 12,
        })

    @staticmethod
    def clock_response(request):
        assert request.get("think") is False, "Expected thinking disabled for this deployment"
        assert request.get("stream") is False, "Expected a non-streaming turn"
        assert request["options"]["num_predict"] > 0, "Expected an output token cap"
        assert [tool["function"]["name"] for tool in request["tools"]] == ["clock_utc"]
        messages = request["messages"]
        if messages[-1]["role"] == "user":
            assert "clock_utc" in messages[-1]["content"]
            return {
                "role": "assistant", "content": "",
                "tool_calls": [{"function": {"index": 0, "name": "clock_utc", "arguments": {}}}],
            }

        assert messages[-1]["role"] == "tool", "Expected the native tool result"
        assert messages[-2]["tool_calls"][0]["function"]["name"] == "clock_utc"
        assert messages[-1]["tool_call_id"], "Expected the gateway's tool call ID to round trip"
        result = json.loads(messages[-1]["content"])
        assert result["ok"] and result["value"]["utc"].endswith("Z")
        return {"role": "assistant", "content": f"Current UTC timestamp is {result['value']['utc']}."}


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 11434), Fixture).serve_forever()
