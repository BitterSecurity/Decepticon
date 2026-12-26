"""Default Soundwave publication uses the filesystem tools' run-bound storage."""

from __future__ import annotations

import asyncio
import hashlib
import json
from importlib import import_module
from types import SimpleNamespace

import pytest
from deepagents.backends import CompositeBackend
from deepagents.backends.filesystem import FilesystemBackend
from langchain.agents.middleware.types import ToolCallRequest
from langchain_core.language_models.fake_chat_models import FakeMessagesListChatModel
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage

from decepticon.backends.http_transport import HTTPTransportSandbox
from decepticon.middleware.filesystem import FilesystemMiddleware


class ScriptedPlanningModel(FakeMessagesListChatModel):
    def bind_tools(self, tools, **kwargs):
        return self


@pytest.fixture
def bundle():
    name = {"engagement_name": "planning-storage"}
    return {
        "roe.json": {
            **name,
            "client": "Fixture",
            "start_date": "2026-12-26",
            "end_date": "2026-12-27",
            "engagement_type": "external",
            "testing_window": "24/7",
            "in_scope": [{"target": "https://target.example", "type": "web_url"}],
            "authorization_reference": "operator-fixture-roe",
        },
        "threat-profile.json": {
            **name,
            "actor_name": "External tester",
            "tier": "tier-1",
            "sophistication": "low",
            "motivation": "validation",
        },
        "conops.json": {**name, "executive_summary": "Review planning documents only."},
        "deconfliction.json": name,
        "contact.json": {
            **name,
            "primary_operator": {
                "name": "Operator",
                "role": "Primary Operator",
                "channel": "local:console",
            },
        },
        "data-handling.json": name,
        "abort.json": name,
        "cleanup.json": name,
    }


class StoredBackend:
    """Separate physical storage with observable, mutable raw document reads."""

    def __init__(self, root):
        self.files = FilesystemBackend(root_dir=root, virtual_mode=True)
        self.reads = []
        self.transform = None

    def __getattr__(self, name):
        return getattr(self.files, name)

    def download_files(self, paths):
        results = self.files.download_files(paths)
        for result in results:
            self.reads.append(result.path)
            if self.transform:
                self.transform(result, len(self.reads))
        return results


def _runtime(workspace="/workspace/planning-storage", *, identity="sandbox-a"):
    return SimpleNamespace(
        state={"workspace_path": workspace},
        config={
            "configurable": {
                "workspace_path": workspace,
                "sandbox_url": identity,
                "sandbox_token": "fixture-" + identity,
                "target_value": "https://target.example",
                "authorization_confirmed": True,
            }
        },
        tool_call_id="planning-storage-call",
    )


def _compose(monkeypatch, backend, **kwargs):
    soundwave = import_module("decepticon.agents.standard.soundwave")
    captured = {}

    def capture(*args, **options):
        captured.update(options)
        return SimpleNamespace(with_config=lambda config: captured)

    monkeypatch.setattr(soundwave, "create_agent", capture)
    monkeypatch.setattr(soundwave, "load_plugin_callbacks", lambda **kwargs: [])
    composition = soundwave.create_soundwave_agent(
        backend=backend,
        llm=ScriptedPlanningModel(responses=[AIMessage(content="fixture")]),
        fallback_models=[],
        system_prompt="Prepare documents only.",
        **kwargs,
    )
    filesystem = next(
        layer for layer in composition["middleware"] if isinstance(layer, FilesystemMiddleware)
    )
    tools = {tool.name: tool for tool in [*composition["tools"], *filesystem.tools]}
    return filesystem, tools


def _call(filesystem, tools, runtime, name, **args):
    request = ToolCallRequest(
        tool_call={"name": name, "args": args, "id": runtime.tool_call_id, "type": "tool_call"},
        tool=tools[name],
        state=runtime.state,
        runtime=runtime,
    )

    def handler(req):
        result = req.tool.func(**req.tool_call["args"], runtime=req.runtime)
        return (
            ToolMessage(content=result, name=name, tool_call_id=runtime.tool_call_id)
            if isinstance(result, str)
            else result
        )

    result = filesystem.wrap_tool_call(request, handler)
    return result.text if name == "complete_engagement_planning" else result


def _write_with_tools(filesystem, tools, runtime, store, bundle):
    root = runtime.state["workspace_path"]
    write = store.write(root + "/plan/roe.json", json.dumps(bundle["roe.json"]))
    assert write.error is None
    for filename, document in bundle.items():
        if filename != "roe.json":
            result = _call(
                filesystem,
                tools,
                runtime,
                "write_file",
                file_path="/workspace/plan/" + filename,
                content=json.dumps(document),
            )
            assert result.status == "success", result


def _host_bundle(root, bundle):
    (root / "plan").mkdir(parents=True)
    for filename, document in bundle.items():
        (root / "plan" / filename).write_text(json.dumps(document), encoding="utf-8")


@pytest.fixture
def completion_events(monkeypatch):
    module = import_module("decepticon.tools.interaction.complete_planning")
    events = []
    monkeypatch.setattr(module, "_safe_writer", lambda: events.append)
    return module, events


def test_default_factory_publishes_only_bundle_written_by_its_filesystem(
    tmp_path, monkeypatch, bundle, completion_events
):
    module, events = completion_events
    host = tmp_path / "host"
    host.mkdir()
    remote = StoredBackend(tmp_path / "sandbox")
    filesystem, tools = _compose(monkeypatch, remote)
    runtime = _runtime()
    monkeypatch.setattr(module, "_runtime_context", lambda: (str(host), "", True))
    _write_with_tools(filesystem, tools, runtime, remote, bundle)
    roe_before = remote.download_files([runtime.state["workspace_path"] + "/plan/roe.json"])[0]
    remote.reads.clear()

    assert "ready. Review" in _call(filesystem, tools, runtime, "complete_engagement_planning")
    assert len(remote.reads) == 16
    assert set(remote.reads) == {
        runtime.state["workspace_path"] + "/plan/" + filename for filename in bundle
    }
    digest = hashlib.sha256()
    for filename, document in bundle.items():
        digest.update(filename.encode() + b"\0" + json.dumps(document).encode() + b"\0")
    assert events == [
        {
            "type": "planning_draft_ready",
            "agent": "soundwave",
            "id": "",
            "bundle_digest": digest.hexdigest(),
        }
    ]
    assert (
        _call(
            filesystem,
            tools,
            runtime,
            "write_file",
            file_path="/workspace/plan/roe.json",
            content="{}",
        ).status
        == "error"
    )
    assert (
        _call(
            filesystem,
            tools,
            runtime,
            "edit_file",
            file_path="/workspace/plan/roe.json",
            old_string="operator-fixture-roe",
            new_string="changed",
        ).status
        == "error"
    )
    assert remote.download_files([roe_before.path])[0].content == roe_before.content
    assert not (host / ".planning-draft-ready").exists()
    assert not (remote.files.cwd / "workspace/planning-storage/.planning-draft-ready").exists()


@pytest.mark.parametrize(
    "failure", ["host-only", "missing", "corrupt", "oversized", "changed", "error"]
)
def test_default_factory_refuses_bad_backend_without_using_valid_host_bundle(
    tmp_path, monkeypatch, bundle, completion_events, failure
):
    module, events = completion_events
    host = tmp_path / "host"
    _host_bundle(host, bundle)
    monkeypatch.setattr(module, "_runtime_context", lambda: (str(host), "", True))
    remote = StoredBackend(tmp_path / "sandbox")
    filesystem, tools = _compose(monkeypatch, remote)
    runtime = _runtime()
    if failure != "host-only":
        _write_with_tools(filesystem, tools, runtime, remote, bundle)
        if failure == "missing":
            remote.files._resolve_path(
                runtime.state["workspace_path"] + "/plan/cleanup.json"
            ).unlink()

    def transform(response, count):
        if failure == "error":
            raise RuntimeError("private-fixture-token-and-url")
        if response.path.endswith("/conops.json"):
            if failure == "corrupt":
                response.content = b"{"
            elif failure == "oversized":
                response.content = b" " * (512 * 1024 + 1)
            elif failure == "changed" and count > 8:
                response.content += b" "

    remote.transform = transform
    result = _call(filesystem, tools, runtime, "complete_engagement_planning")
    assert "ready. Review" not in result
    assert "private-fixture-token-and-url" not in result
    assert events == []
    assert not (host / ".planning-draft-ready").exists()


def test_default_factory_redacts_backend_resolution_failure_without_host_fallback(
    tmp_path, monkeypatch, bundle, completion_events
):
    module, events = completion_events
    host = tmp_path / "host"
    _host_bundle(host, bundle)
    monkeypatch.setattr(module, "_runtime_context", lambda: (str(host), "", True))

    def refuse(config):
        raise RuntimeError("private-resolver-fixture-token-and-url")

    monkeypatch.setattr("decepticon.backends.build_sandbox_backend", refuse)
    backend = HTTPTransportSandbox("http://127.0.0.1:1/unused-construction")
    filesystem, tools = _compose(monkeypatch, backend)
    result = _call(filesystem, tools, _runtime(), "complete_engagement_planning")
    assert "could not be confirmed" in result
    assert "private-resolver-fixture-token-and-url" not in result
    assert events == []
    assert not (host / ".planning-draft-ready").exists()


@pytest.mark.asyncio
@pytest.mark.parametrize("same_workspace", [False, True])
async def test_default_factory_rebinds_backend_identity_and_isolates_concurrent_workspaces(
    tmp_path, monkeypatch, bundle, completion_events, same_workspace
):
    _, events = completion_events
    stores = {name: StoredBackend(tmp_path / name) for name in ("sandbox-a", "sandbox-b")}
    resolutions = []

    def resolve(config):
        configurable = config["configurable"]
        resolutions.append((configurable["sandbox_url"], configurable["sandbox_token"]))
        return stores[configurable["sandbox_url"]]

    monkeypatch.setattr("decepticon.backends.build_sandbox_backend", resolve)
    construction = HTTPTransportSandbox("http://127.0.0.1:1/unused-construction")
    soundwave = import_module("decepticon.agents.standard.soundwave")
    monkeypatch.setattr(soundwave, "build_sandbox_backend", lambda: construction)
    # Leave backend unset: exercise the factory's real default composite,
    # including its local /skills/ route and per-run sandbox replacement.
    filesystem, tools = _compose(monkeypatch, None)
    backend = filesystem._unscoped_backend
    runtimes = [
        _runtime("/workspace/shared" if same_workspace else f"/workspace/{name}", identity=name)
        for name in stores
    ]
    for runtime, store in zip(runtimes, stores.values(), strict=True):
        _write_with_tools(filesystem, tools, runtime, store, bundle)
        store.reads.clear()
    # State, not a conflicting configurable workspace, is the filesystem authority.
    for runtime in runtimes:
        runtime.config["configurable"]["workspace_path"] = "/workspace/stale-config"
    entered = 0
    both_ready = asyncio.Event()

    async def publish(runtime):
        nonlocal entered
        request = ToolCallRequest(
            tool_call={
                "name": "complete_engagement_planning",
                "args": {},
                "id": runtime.tool_call_id,
                "type": "tool_call",
            },
            tool=tools["complete_engagement_planning"],
            state=runtime.state,
            runtime=runtime,
        )

        async def handler(req):
            nonlocal entered
            entered += 1
            if entered == 2:
                both_ready.set()
            await both_ready.wait()
            result = await asyncio.to_thread(req.tool.func, runtime=req.runtime)
            return ToolMessage(
                content=result,
                name="complete_engagement_planning",
                tool_call_id=runtime.tool_call_id,
            )

        return (await filesystem.awrap_tool_call(request, handler)).text

    results = await asyncio.gather(*(publish(runtime) for runtime in runtimes))
    assert all("ready. Review" in result for result in results)
    assert len(events) == 2
    assert set(resolutions) == {(name, "fixture-" + name) for name in stores}
    for runtime, store in zip(runtimes, stores.values(), strict=True):
        assert len(store.reads) == 16
        assert all(
            path.startswith(runtime.state["workspace_path"] + "/plan/") for path in store.reads
        )
    assert backend.default is construction
    assert "No engagement workspace" in filesystem.backend.read("/workspace/plan/roe.json").error


@pytest.mark.parametrize("transition", ["revoked", "changed"])
def test_default_factory_revalidates_binding_during_publication_and_preserves_skills_route(
    tmp_path, monkeypatch, bundle, completion_events, transition
):
    module, events = completion_events
    host = tmp_path / "host"
    _host_bundle(host, bundle)
    monkeypatch.setattr(module, "_runtime_context", lambda: (str(host), "", True))
    stores = {name: StoredBackend(tmp_path / name) for name in ("first", "changed")}
    active = "first"

    def resolve(config):
        if active == "revoked":
            raise RuntimeError("private-revoked-binding-fixture")
        return stores[active]

    monkeypatch.setattr("decepticon.backends.build_sandbox_backend", resolve)
    skills = FilesystemBackend(root_dir=tmp_path / "skills", virtual_mode=True)
    write = skills.write("/guide.txt", "Trusted planning reference.")
    assert write.error is None
    backend = CompositeBackend(
        default=HTTPTransportSandbox("http://127.0.0.1:1/unused-construction"),
        routes={"/skills/": skills},
    )
    filesystem, tools = _compose(monkeypatch, backend)
    runtime = _runtime("/workspace/shared")
    _write_with_tools(filesystem, tools, runtime, stores["first"], bundle)
    active = "changed"
    replacement_bundle = {
        **bundle,
        "conops.json": {
            **bundle["conops.json"],
            "executive_summary": "A different draft in a changed binding.",
        },
    }
    _write_with_tools(filesystem, tools, runtime, stores["changed"], replacement_bundle)
    active = "first"
    # A rebind must preserve actual skill retrieval, not send /skills to the
    # remote workspace or reconstruct the construction-time composite.
    rebound = filesystem._get_backend(runtime)._backend
    reference = rebound.read("/skills/guide.txt")
    assert reference.file_data is not None
    assert reference.file_data["content"] == "Trusted planning reference."
    assert rebound.routes["/skills/"] is skills

    def change_binding_after_initial_read(response, count):
        nonlocal active
        if count == 8:
            active = transition

    stores["first"].transform = change_binding_after_initial_read
    result = _call(filesystem, tools, runtime, "complete_engagement_planning")
    assert "ready. Review" not in result
    assert "private-revoked-binding-fixture" not in result
    assert events == []
    assert len(stores["first"].reads) == 8
    assert not (host / ".planning-draft-ready").exists()

    # A later publication revalidates the current binding rather than keeping
    # the denied backend or a previously staged bundle alive.
    active = "changed"
    assert "ready. Review" in _call(filesystem, tools, runtime, "complete_engagement_planning")
    assert len(events) == 1
    assert backend.default is not stores["changed"]


def test_default_completion_uses_replaced_filesystem_backend_not_factory_argument(
    tmp_path, monkeypatch, bundle, completion_events
):
    _, events = completion_events
    unused = StoredBackend(tmp_path / "unused")
    authoritative = StoredBackend(tmp_path / "authoritative")
    filesystem, tools = _compose(
        monkeypatch,
        unused,
        middleware=[FilesystemMiddleware(backend=authoritative, plan_only=True)],
    )
    runtime = _runtime()
    _write_with_tools(filesystem, tools, runtime, authoritative, bundle)
    assert "ready. Review" in _call(filesystem, tools, runtime, "complete_engagement_planning")
    assert len(events) == 1
    assert unused.reads == []


@pytest.mark.parametrize("source", ["local", "explicit", "error"])
def test_factory_preserves_explicit_provider_selection_and_redaction(
    tmp_path, monkeypatch, bundle, completion_events, source
):
    module, events = completion_events
    host = tmp_path / "host"
    _host_bundle(host, bundle)
    monkeypatch.setattr(module, "_runtime_context", lambda: (str(host), "", True))
    remote = StoredBackend(tmp_path / "empty-sandbox")
    provider_calls = []

    class Source:
        def read_document(self, filename):
            return (host / "plan" / filename).read_bytes(), "trusted-revision"

    def provider(runtime):
        provider_calls.append(runtime)
        if source == "error":
            raise RuntimeError("private-fixture-token-and-url")
        return None if source == "local" else Source()

    filesystem, tools = _compose(monkeypatch, remote, planning_document_source=provider)
    runtime = _runtime()
    result = _call(filesystem, tools, runtime, "complete_engagement_planning")
    assert provider_calls == [runtime]
    assert ("ready. Review" in result) is (source != "error")
    assert len(events) == (0 if source == "error" else 1)
    assert "private-fixture-token-and-url" not in result
    assert remote.reads == []
    assert (host / ".planning-draft-ready").exists() is (source == "local")


def test_default_composition_smoke_writes_and_publishes_without_model_provider(
    tmp_path, monkeypatch, bundle
):
    """Run the real default factory, middleware and graph using scripted tool calls."""
    soundwave = import_module("decepticon.agents.standard.soundwave")
    backend = FilesystemBackend(root_dir=tmp_path / "sandbox", virtual_mode=True)
    workspace = "/workspace/planning-storage"
    write = backend.write(workspace + "/plan/roe.json", json.dumps(bundle["roe.json"]))
    assert write.error is None
    writes = [
        {
            "name": "write_file",
            "args": {
                "file_path": "/workspace/plan/" + filename,
                "content": json.dumps(document),
            },
            "id": "write-" + filename,
            "type": "tool_call",
        }
        for filename, document in bundle.items()
        if filename != "roe.json"
    ]
    model = ScriptedPlanningModel(
        responses=[
            AIMessage(content="", tool_calls=writes),
            AIMessage(
                content="",
                tool_calls=[
                    {
                        "name": "complete_engagement_planning",
                        "args": {},
                        "id": "publish-draft",
                        "type": "tool_call",
                    }
                ],
            ),
            AIMessage(content="Draft remains in Plan for operator review."),
        ]
    )
    monkeypatch.setattr(soundwave, "load_plugin_callbacks", lambda **kwargs: [])
    graph = soundwave.create_soundwave_agent(backend=backend, llm=model, fallback_models=[])
    chunks = list(
        graph.stream(
            {"messages": [HumanMessage(content="Prepare only this planning fixture.")]},
            _runtime(workspace).config,
            stream_mode=["values", "custom"],
        )
    )
    events = [
        value
        for mode, value in chunks
        if mode == "custom" and value.get("type") == "planning_draft_ready"
    ]
    final = [value for mode, value in chunks if mode == "values"][-1]
    assert len(events) == 1 and events[0]["id"] == "publish-draft"
    assert len(events[0]["bundle_digest"]) == 64
    tool_messages = [message for message in final["messages"] if isinstance(message, ToolMessage)]
    assert all(message.status == "success" for message in tool_messages)
    assert any(
        message.tool_call_id == "publish-draft" and "ready. Review" in message.text
        for message in tool_messages
    )
    assert "workflow_snapshot" not in final
    assert not backend._resolve_path(workspace + "/.planning-draft-ready").exists()
    assert (
        json.loads(backend.download_files([workspace + "/plan/roe.json"])[0].content)
        == (bundle["roe.json"])
    )
