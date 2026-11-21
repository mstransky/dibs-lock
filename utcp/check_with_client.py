"""Run utcp/dibs-manual.json through the real UTCP Python client.

    pip install utcp utcp-cli utcp-file
    dibsd --dev                      # note the port; put `dibs` on PATH
    python utcp/check_with_client.py utcp/dibs-manual.json 127.0.0.1:PORT
"""
import asyncio
import json
import sys

from utcp.utcp_client import UtcpClient


async def main(manual, addr):
    client = await UtcpClient.create(config={
        "manual_call_templates": [{
            "name": "dibs",
            "call_template_type": "file",
            # The client only registers tools whose protocol is allowed here.
            "allowed_communication_protocols": ["cli"],
            "file_path": manual,
        }],
        # Variables are namespaced by manual name: <manual>_<VARIABLE>.
        "variables": {"dibs_DIBS_ADDR": addr},
    })
    tools = sorted(t.name for t in await client.search_tools("dibs", limit=50))
    print("tools:", tools)
    assert len(tools) == 8, tools

    a = await client.call_tool("dibs.dibs_acquire", {
        "key": "order/7", "actor": "agent-1", "kind": "autonomous",
        "window_ms": 30000, "wait_timeout_ms": 2000})
    assert a["result"] == "owner", a
    token = str(a["token"])
    s = await client.call_tool("dibs.dibs_status", {"key": "order/7"})
    assert s["record"]["owner"]["token"] == a["token"], s
    r = await client.call_tool("dibs.dibs_release_with_change", {
        "key": "order/7", "token": token, "version": "v2",
        "fields": "total", "idempotency_key": "w1"})
    assert r["result"] == "ok", r
    o = await client.call_tool("dibs.dibs_outcome", {"idempotency_key": "w1"})
    assert o["outcome"]["version"] == "v2", o
    s = await client.call_tool("dibs.dibs_status", {"key": "order/7"})
    assert s["record"] is None, s
    print("ok: acquire, status, release_with_change, outcome, idle")


asyncio.run(main(sys.argv[1], sys.argv[2]))
