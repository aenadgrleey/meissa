"""A local client that deliberately drops a diff, resyncs and acts on the snapshot."""
import json
from pathlib import Path
import socket
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def check(peer):
    peer.settimeout(8)
    with peer.makefile("rb") as source:
        def receive():
            return json.loads(source.readline())

        def call(tool, **args):
            data = json.dumps(dict(tool=tool, **args)).encode()
            peer.sendall(data + b"\n")
            return receive()

        screen = receive()
        assert screen["type"] == "screen" and screen["rev"] == 1
        assert "increase" in screen["intents"]
        assert "set_target" in screen["intents"]
        assert all("intent" not in e for e in screen["elements"].values())
        # Intentionally leave the cache at rev 1.
        dropped = call("dispatch", rev=1, intent="increase")
        assert dropped["type"] == "diff" and dropped["rev"] == 2
        delta = call("dispatch", rev=2, intent="increase")
        assert delta["from"] != screen["rev"]
        screen = call("get_screen")
        state = call("get_ui_state")
        assert screen["rev"] == state["rev"] == 3
        assert state["state"]["temperature_c"] == 20
        assert screen["elements"]["living.temperature"]["text"] == "20 °C"
        assert screen["elements"]["living.target"]["text"] == "22 °C"
        stale = call("dispatch", rev=1, intent="increase")
        assert stale["type"] == "error" and stale["reason"] == "stale revision"
        delta = call("dispatch", rev=screen["rev"], intent="decrease")
        assert delta["from"] == 3 and delta["rev"] == 4
        assert list(delta["changes"]) == ["living.temperature"]
        assert delta["changes"]["living.temperature"]["+"]["text"] == "19 °C"
        assert delta["intents"] == state["intents"] == screen["intents"]
        invalid = call("dispatch", rev=4, intent="set_target", args={"celsius": 99})
        assert invalid["type"] == "error" and invalid["rev"] == 4
        delta = call("dispatch", rev=4, intent="set_target", args={"celsius": 24})
        assert delta["changes"]["living.target"]["+"]["text"] == "24 °C"
        assert delta["rev"] == 5 and "set_target" in delta["intents"]
        assert call("get_ui_state")["state"]["target_c"] == 24
        delta = call("dispatch", rev=5, intent="start_auto")
        assert "stop_auto" in delta["intents"] and "start_auto" not in delta["intents"]
        print("Recovered at rev 3. Set target to 24 °C without a UI control. Catalog updated at rev 6.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir=ROOT) as folder, socket.socket(socket.AF_UNIX) as listener:
        path = str(Path(folder) / "agent.sock")
        listener.bind(path)
        listener.listen(1)
        listener.settimeout(8)
        app = subprocess.Popen([ROOT / "target/debug/blitz-agent", "--connect", path])
        try:
            peer, _ = listener.accept()
            with peer:
                check(peer)
            assert app.wait(timeout=5) == 0
        finally:
            if app.poll() is None:
                app.terminate()
                app.wait()
