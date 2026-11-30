"""Bridge smoke tests beyond the shared vectors: exception mapping, custom
LLM callables, sync callables, concurrent sessions, view readers."""

from __future__ import annotations

import asyncio

import pytest

import cleverhans_agent

REGISTRY = {
    "spec_version": "0.1",
    "blocks": [
        {
            "block_type": "confirm",
            "slots": [{"name": "title", "type": "string", "required": False}],
        }
    ],
    "actions": [
        {
            "id": "record.touch",
            "description": "Touch the selected record",
            "params": [
                {"name": "recordId", "type": "string", "source": "context", "required": True}
            ],
            "block_type": "confirm",
            "mutates": True,
            "authz_key": "record.touch",
        }
    ],
    "context_params": {"recordId": "selected_record_id"},
}

INIT = {
    "type": "init",
    "spec_version": "0.1.0-draft",
    "context": {"route": "/records/r-1", "selected_record_id": "r-1"},
}
ASK = {"type": "user_message", "text": "touch it", "client_msg_id": "c-1"}
TOOL_CALL_SCRIPT = [[{"tool_call": {"name": "record.touch", "arguments": {}}}]]


def make_agent(handler, *, llm=None, authorize=None):
    async def dry_run(params, principal):
        return {"affected_count": 1, "sample_ids": [params["recordId"]]}

    return cleverhans_agent.Agent(
        registry=REGISTRY,
        handlers={"record.touch": handler},
        dry_runs={"record.touch": dry_run},
        authorize=authorize,
        llm=llm or {"provider": "scripted", "script": TOOL_CALL_SCRIPT},
    )


async def propose_and_confirm(agent, principal):
    session = agent.session(principal)
    await session.handle_collect(INIT)
    events = await session.handle_collect(ASK)
    proposals = [event for event in events if event["type"] == "action_proposal"]
    assert proposals, f"no proposal in {events!r}"
    confirm = {"type": "confirm_action", "proposal_id": proposals[0]["proposal_id"]}
    return await session.handle_collect(confirm)


def test_handler_sees_principal_and_result_flows_back():
    async def handler(params, principal):
        return {"touched": params["recordId"], "by": principal["user_id"]}

    events = asyncio.run(propose_and_confirm(make_agent(handler), {"user_id": "alex"}))

    assert events[-1]["state"] == "executed"
    assert events[-1]["result"] == {"touched": "r-1", "by": "alex"}


def test_rejected_exception_maps_to_failed_with_reason():
    async def handler(params, principal):
        raise cleverhans_agent.Rejected("record is locked")

    events = asyncio.run(propose_and_confirm(make_agent(handler), {"user_id": "alex"}))

    assert events[-1]["state"] == "failed"
    assert "record is locked" in events[-1]["reason"]


def test_authorize_deny_string_declines_without_proposal():
    async def handler(params, principal):
        raise AssertionError("must never run")

    async def authorize(principal, action_id, params):
        return "editors only"

    async def main():
        agent = make_agent(handler, authorize=authorize)
        session = agent.session({"user_id": "alex"})
        await session.handle_collect(INIT)
        return await session.handle_collect(ASK)

    events = asyncio.run(main())

    assert all(event["type"] != "action_proposal" for event in events), events
    assert events[-1] == {**events[-1], "type": "chat_message", "done": True}


def test_custom_llm_callable_drives_a_turn():
    async def llm(request):
        assert request["messages"][0]["role"] == "system"
        assert request["tools"][0]["name"] == "record.touch"
        return [{"tool_call": {"name": "record.touch", "arguments": {}}}]

    async def handler(params, principal):
        return {"ok": True}

    events = asyncio.run(propose_and_confirm(make_agent(handler, llm=llm), {"user_id": "a"}))

    assert events[-1]["state"] == "executed"


def test_sync_handler_works_too():
    def handler(params, principal):
        return {"sync": True}

    events = asyncio.run(propose_and_confirm(make_agent(handler), {"user_id": "a"}))

    assert events[-1]["result"] == {"sync": True}


def test_rejected_subclass_still_maps_to_failed():
    class DocumentLocked(cleverhans_agent.Rejected):
        pass

    async def handler(params, principal):
        raise DocumentLocked("locked by another user")

    events = asyncio.run(propose_and_confirm(make_agent(handler), {"user_id": "alex"}))

    assert events[-1]["state"] == "failed"
    assert "locked by another user" in events[-1]["reason"]


def test_unrelated_exception_named_rejected_is_internal():
    class Rejected(Exception):  # a user's own class, NOT cleverhans_agent.Rejected
        pass

    async def handler(params, principal):
        raise Rejected("secret internal detail")

    events = asyncio.run(propose_and_confirm(make_agent(handler), {"user_id": "alex"}))

    assert events[-1]["state"] == "failed"
    assert events[-1]["reason"].startswith("internal"), events[-1]


def test_undrained_concurrent_handles_keep_frame_order():
    async def handler(params, principal):
        return {"ok": True}

    async def main():
        agent = make_agent(handler)
        session = agent.session({"user_id": "a"})
        # Queue init and user_message WITHOUT draining the first turn: the
        # session worker must still process them in call order, so init
        # lands first and the session never sees an init-first violation.
        first = session.handle_collect(INIT)
        second = session.handle_collect(ASK)
        events_first, events_second = await asyncio.gather(first, second)
        return events_first, events_second, session.closed

    events_first, events_second, closed = asyncio.run(main())

    assert not closed, "frame order was violated: session closed by init_required"
    assert events_first == []
    assert any(event["type"] == "action_proposal" for event in events_second), events_second


def test_session_closed_after_init_first_violation():
    async def handler(params, principal):
        return {}

    async def main():
        agent = make_agent(handler)
        session = agent.session({"user_id": "a"})
        events = await session.handle_collect(ASK)  # no init first
        later = await session.handle_collect(INIT)  # post-close: nothing
        return events, later, session.closed

    events, later, closed = asyncio.run(main())

    assert closed
    assert events[-1] == {**events[-1], "code": "init_required", "recoverable": False}
    assert later == []


def test_close_code_and_reason_name_the_error_that_ended_the_session():
    async def handler(params, principal):
        return {}

    async def main():
        agent = make_agent(handler)
        session = agent.session({"user_id": "a"})
        before = (session.closed, session.close_code, session.close_reason)
        events = await session.handle_collect({**INIT, "spec_version": "9.9"})
        later = await session.handle_collect(ASK)  # post-close: nothing
        after = (session.closed, session.close_code, session.close_reason)
        return before, events, later, after

    before, events, later, after = asyncio.run(main())

    assert before == (False, None, None)
    assert [(e["code"], e["recoverable"]) for e in events] == [
        ("unsupported_spec_version", False)
    ]
    assert later == []
    assert after == (True, 1008, "unsupported_spec_version")


def test_an_unknown_message_type_is_ignored_and_init_is_still_required_first():
    async def handler(params, principal):
        return {}

    async def main():
        agent = make_agent(handler)
        session = agent.session({"user_id": "a"})
        ignored = await session.handle_collect({"type": "frobnicate"})
        opened = await session.handle_collect(INIT)
        return ignored, opened, session.closed

    ignored, opened, closed = asyncio.run(main())

    assert ignored == []
    assert opened == []
    assert not closed


def test_the_subprotocol_name_is_exported():
    assert cleverhans_agent.SUBPROTOCOL == "cleverhans.v0.1"


def test_concurrent_sessions_do_not_interfere():
    async def handler(params, principal):
        await asyncio.sleep(0.01)
        return {"by": principal["user_id"]}

    async def main():
        agent_a = make_agent(handler)
        agent_b = make_agent(handler)
        return await asyncio.gather(
            propose_and_confirm(agent_a, {"user_id": "a"}),
            propose_and_confirm(agent_b, {"user_id": "b"}),
        )

    events_a, events_b = asyncio.run(main())

    assert events_a[-1]["result"] == {"by": "a"}
    assert events_b[-1]["result"] == {"by": "b"}


VIEWS_REGISTRY = {
    **REGISTRY,
    "views": [
        {
            "id": "record.summary",
            "description": "The selected record: title and status",
            "params": [
                {"name": "recordId", "type": "string", "source": "context", "required": True}
            ],
            "authz_key": "record.read",
        }
    ],
}
INIT_WITH_VIEW = {**INIT, "context": {**INIT["context"], "views": ["record.summary"]}}


def ask_with_view(reader):
    """One chat turn with the view in context; returns the events and the
    text of every message the model was shown."""
    requests = []

    async def llm(request):
        requests.append(request)
        return [{"text": "It is the quarterly plan."}]

    async def handler(params, principal):
        return {}

    async def dry_run(params, principal):
        return {"affected_count": 1}

    async def main():
        agent = cleverhans_agent.Agent(
            registry=VIEWS_REGISTRY,
            handlers={"record.touch": handler},
            dry_runs={"record.touch": dry_run},
            view_readers={"record.summary": reader},
            llm=llm,
        )
        session = agent.session({"user_id": "alex"})
        await session.handle_collect(INIT_WITH_VIEW)
        return await session.handle_collect(ASK)

    events = asyncio.run(main())
    shown = ["\n".join(m["content"] for m in request["messages"]) for request in requests]
    return events, shown


def test_a_view_is_read_as_the_principal_and_shown_to_the_model():
    reads = []

    async def reader(params, principal):
        reads.append((params, principal))
        return {"title": "Quarterly plan", "status": "draft"}

    events, shown = ask_with_view(reader)

    assert reads == [({"recordId": "r-1"}, {"user_id": "alex"})]
    assert len(shown) == 1 and "Quarterly plan" in shown[0]
    assert events[-1] == {**events[-1], "type": "chat_message", "done": True}


def test_a_sync_reader_works_too():
    def reader(params, principal):
        return {"title": "Quarterly plan"}

    _, shown = ask_with_view(reader)

    assert "Quarterly plan" in shown[0]


@pytest.mark.parametrize("error", [cleverhans_agent.Rejected, RuntimeError])
def test_a_failing_reader_is_not_shown_and_its_error_does_not_reach_the_model(error):
    async def reader(params, principal):
        raise error("store unavailable")

    events, shown = ask_with_view(reader)

    assert len(shown) == 1
    assert "store unavailable" not in shown[0]
    assert "<view id=" not in shown[0]
    assert events[-1] == {**events[-1], "type": "chat_message", "done": True}


def test_a_view_without_a_reader_fails_construction_naming_the_view():
    async def handler(params, principal):
        return {}

    with pytest.raises(ValueError, match="no view reader registered for view `record.summary`"):
        cleverhans_agent.Agent(
            registry=VIEWS_REGISTRY,
            handlers={"record.touch": handler},
            dry_runs={"record.touch": handler},
            llm={"provider": "scripted", "script": []},
        )


def test_a_reader_that_matches_no_view_fails_construction_naming_it():
    async def handler(params, principal):
        return {}

    with pytest.raises(ValueError, match="view_readers entry `record.history` matches no view"):
        cleverhans_agent.Agent(
            registry=REGISTRY,
            handlers={"record.touch": handler},
            dry_runs={"record.touch": handler},
            view_readers={"record.history": handler},
            llm={"provider": "scripted", "script": []},
        )


def test_a_built_in_provider_takes_the_deadline_and_idle_timeout_in_seconds():
    async def handler(params, principal):
        return {}

    make_agent(
        handler,
        llm={"provider": "ollama", "model": "qwen3", "timeout_secs": 45, "idle_timeout_secs": 10},
    )


@pytest.mark.parametrize("bad", [0, -1, 1.5, "30"])
def test_a_timeout_that_is_not_a_positive_whole_number_fails_construction(bad):
    async def handler(params, principal):
        return {}

    with pytest.raises(ValueError, match="`timeout_secs` as a positive whole number of seconds"):
        make_agent(
            handler,
            llm={
                "provider": "openai",
                "model": "m",
                "base_url": "http://localhost:8000/v1",
                "timeout_secs": bad,
            },
        )
