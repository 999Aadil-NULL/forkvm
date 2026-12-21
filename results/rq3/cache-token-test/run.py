"""Does usage.prompt_tokens count the whole prompt whatever the server's cache state? (HANDOFF L3)

Independent truth: llama-server's own /tokenize on the ChatML text Ollama renders.
Run: PYTHONPATH=python/forkvm_sdk:python .venv/bin/python results/rq3/cache-token-test/run.py
"""

import json
import re
from pathlib import Path

import requests
from agent import harness as H
from agent import memguard as M

OUT = Path(__file__).with_name("requests.jsonl")
src = Path("python/agent/harness.py").read_text()
prompts = {
    f"{n}c-{i}": f"Case {n}/{i}. Name one defect.\n\n" + src[i * 9000 : i * 9000 + n]
    for n in (1000, 3000, 7000)
    for i in range(4)
}
print("restart:", M.restart_ollama())
(pid,) = M.pids("llama-server")
port = re.search(r"--port\0(\d+)", Path(f"/proc/{pid}/cmdline").read_text()).group(1)


def truth(user: str) -> int:
    turns = (("system", H.SYSTEM), ("user", user))
    text = "".join(f"<|im_start|>{role}\n{t}<|im_end|>\n" for role, t in turns) + "<|im_start|>assistant\n"
    body = {"content": text, "add_special": False, "parse_special": True}
    return len(requests.post(f"http://127.0.0.1:{port}/tokenize", json=body, timeout=30).json()["tokens"])


def ask(user: str) -> dict:
    body = {
        "model": "qwen2.5-coder:7b",
        "seed": 7,
        "temperature": 0.8,
        "max_tokens": 40,
        "messages": [{"role": "system", "content": H.SYSTEM}, {"role": "user", "content": user}],
    }
    r = requests.post("http://127.0.0.1:11434/v1/chat/completions", json=body, timeout=120)
    r.raise_for_status()
    return r.json()


rows = []
for phase in ("cold", "warm", "immediate-repeat", "shared-prefix"):
    for k, u in prompts.items():
        user = u + "\nAnswer in five words." if phase == "shared-prefix" else u
        if phase == "immediate-repeat":
            ask(user)
        j = ask(user)
        s = j["usage"]
        rows.append(
            {
                "phase": phase,
                "prompt": k,
                "truth": truth(user),
                "prompt_tokens": s["prompt_tokens"],
                "completion_tokens": s["completion_tokens"],
                "total_tokens": s["total_tokens"],
                "cached": (s.get("prompt_tokens_details") or {}).get("cached_tokens", 0),
                "text": j["choices"][0]["message"]["content"],
            }
        )
OUT.write_text("".join(json.dumps(r) + "\n" for r in rows))
cold = {r["prompt"]: r for r in rows if r["phase"] == "cold"}
bad = [
    r
    for r in rows
    if r["prompt_tokens"] != r["truth"] or r["total_tokens"] != r["prompt_tokens"] + r["completion_tokens"]
]
for ph in ("cold", "warm", "immediate-repeat", "shared-prefix"):
    q = [r for r in rows if r["phase"] == ph]
    same = sum(r["text"] == cold[r["prompt"]]["text"] for r in q)
    print(
        f"{ph:17} n={len(q)} prompt {sum(r['prompt_tokens'] for r in q)} truth {sum(r['truth'] for r in q)} "
        f"cached {sum(r['cached'] for r in q)} same text as cold {same}"
    )
print("mismatches:", len(bad), bad[:2])
print("PASS" if not bad and any(r["cached"] for r in rows) else "FAIL")
