"""Smoke mode's mock LLM: deterministic, recognises the task, fake usage."""

from __future__ import annotations

from agent import fake_env as F
from agent import mock_llm as M
from agent import rollout as R
from agent import tasks as T


def first(task: T.Task) -> list[dict[str, str]]:
    return [
        {"role": "system", "content": R.SYSTEM_PROMPT},
        {"role": "user", "content": R.USER_PROMPT.format(workdir=task.workdir, issue=task.issue.strip())},
    ]


def test_mock_is_deterministic_and_seed_decides_the_path() -> None:
    task = T.load("mi-chunked-strict")
    llm = M.MockLLM([task, T.load("tz-partition-all")])
    good = next(s for s in range(100) if M.good_seed(s))
    bad = next(s for s in range(100) if not M.good_seed(s))
    a = llm.chat(first(task), seed=good, temperature=0.7, max_tokens=1024)
    assert a.text == llm.chat(first(task), seed=good, temperature=0.7, max_tokens=1024).text
    assert "git apply -R" in a.text and task.bug_patch.splitlines()[0] in a.text
    assert llm.chat(first(task), seed=bad, temperature=0.7, max_tokens=1024).text.startswith(
        "<bash>git status"
    )
    after_fix = [*first(task), {"role": "assistant", "content": a.text}, {"role": "user", "content": "ok"}]
    assert "<run_visible_tests/>" in llm.chat(after_fix, seed=bad, temperature=0.7, max_tokens=50).text
    after = [*after_fix, {"role": "assistant", "content": "x"}, {"role": "user", "content": "y"}]
    assert "<submit/>" in llm.chat(after, seed=good, temperature=0.7, max_tokens=50).text
    assert llm.calls == 5 and llm.total > 0
    assert llm.chat([{"role": "user", "content": "ok"}], seed=0, temperature=0, max_tokens=1).text == "ok"


def test_mock_usage_respects_max_tokens() -> None:
    task = T.load("tz-partition-all")
    c = M.MockLLM([task]).chat(first(task), seed=0, temperature=0.7, max_tokens=3)
    assert c.completion_tokens <= 3 and c.prompt_tokens == -(
        -sum(len(m["content"]) for m in first(task)) // 4
    )


def test_toy_tasks_fix_with_canned_action() -> None:
    for tid in F.toy_ids():
        task, orch = F.toy_task(tid), F.toy_orchestrator(tid)
        env = orch.spawn(orch.root)[0]
        from agent.tools import Tools, parse_action

        a = parse_action(M.canned_fix(task))
        assert a is not None and not Tools(orch, env, task).run(a).error  # type: ignore[arg-type]
        assert orch.check(orch.envs[env])
