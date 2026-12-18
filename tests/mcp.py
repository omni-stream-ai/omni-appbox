"""Exercise the stdio tools against a real headless browser."""
import json
import os
import subprocess
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory() as base:
    env=dict(os.environ, XDG_STATE_HOME=base, APPBOX_MCP_PROJECT="test",
             APPBOX_MCP_TARGET=str(root/"examples/counter"))
    agent=subprocess.Popen([root/"target/debug/appbox","mcp"], stdin=subprocess.PIPE,
                           stdout=subprocess.PIPE, text=True, env=env)
    def tool(name, **args):
        message={"jsonrpc":"2.0","method":"tools/call","id":1,
                 "params":{"name":"appbox_"+name,"arguments":args}}
        print(json.dumps(message),file=agent.stdin,flush=True)
        result=json.loads(agent.stdout.readline())["result"]
        assert not result.get("isError"), result
        return json.loads(result["content"][0]["text"])

    try:
        session=tool("start")["session_id"]
        tool("click",session_id=session,x=100,y=80)
        assert tool("check",session_id=session,text="Clicks: 1")["found"]
        assert not tool("check",session_id=session,text="Clicks: 2")["found"]
        for phase in ("touchStart", "touchEnd"):
            tool("touch", session_id=session, x=.1, y=.1, phase=phase)
        assert tool("wait_text", session_id=session, text="Clicks: 2")["found"]
        tool("drag", session_id=session, x=100, y=80, to_x=110, to_y=80)
        tool("stop",session_id=session)
        folder=Path(base)/"appbox/recordings"/session
        report=json.loads((folder/(session+"-report.json")).read_text())
        assert len(report["checks"])==3 and report["ended"]>=report["started"]
        assert all((folder/item["screenshot"]).is_file() for item in report["checks"])
        print("MCP checks and evidence passed")
    finally:
        agent.stdin.close()
        agent.wait(timeout=20)
