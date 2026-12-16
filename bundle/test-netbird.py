"""Exercise two real nodes in a loopback-only namespace with a local reference service."""
from pathlib import Path
import socket, sys, subprocess, tempfile, time, yaml, re
nat=sys.argv[3:] in (["nat"],["fallback"])
fallback=sys.argv[3:]==["fallback"]
assert {name for _, name in socket.if_nameindex()} == ({"lo","wan","w2","w3"} if nat else {"lo"})
app = Path(sys.argv[1]).resolve() / "bin/braid"
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    def run(*args):
        return subprocess.check_output([app, *args],text=True,timeout=15,stderr=subprocess.DEVNULL).strip()
    configs = [root / n / "braid.yaml" for n in ("alpha","beta")]
    invites=[]
    for c in configs:
        run("init","--name",c.parent.name,"--config",c)
        invites.append(run("invite","--config",c,"--endpoint","127.0.0.1:7733").splitlines()[-1])
    log=root/"server"
    with log.open("w") as f, (root/"client").open("w") as client:
        procs=[subprocess.Popen([Path(sys.argv[2]).resolve()],stdout=f,cwd=root)]
        try:
            for _ in range(100):
                if log.read_text():break
                time.sleep(.05)
            addr=log.read_text().strip()
            assert addr.startswith("127.0.0.1:")
            for i,c in enumerate(configs):
                run("join",invites[1-i],"--config",c)
                data=yaml.safe_load(c.read_text())
                (c.parent/"key").write_text("00000000-0000-4000-8000-000000000001")
                data["drivers"]={"direct":{"enabled":False},"netbird":{"setup_key_file":"key","driver_config":{"management_url":"http://"+addr}}}
                if nat:data["drivers"]["netbird"]["driver_config"]["ice_mode"]="auto" if fallback else "direct"
                for peer in data["peers"].values():
                    peer.pop("static_direct",None)
                    peer["underlay"]={"netbird":[f"100.88.0.{2-i}:7733"]}
                c.write_text(yaml.safe_dump(data))
                procs.append(subprocess.Popen((["ip","netns","exec",f"h{i+2}"] if nat else [])+[app,"up","--no-ui","--no-tun","--config",c,"--admin-sock",c.parent/"admin"],stdout=client,stderr=client))
                for _ in range(80):
                    if log.read_text().count("REGISTER")>=i+1:break
                    time.sleep(.05)
                assert log.read_text().count("REGISTER")>=i+1,log.read_text()
            def ping():
                result=run("ping","beta","--count","3","--admin-sock",configs[0].parent/"admin")
                print(result,flush=True)
                return result
            def wait_up():
                for _ in range(30):
                    time.sleep(1)
                    if "primary" in run("status","--admin-sock",configs[0].parent/"admin"):
                        break
                assert "3/3 replies" in ping()
            wait_up()
            assert "SIGNAL" in log.read_text() and ("RELAY" in log.read_text()) != (nat and not fallback)
            print("NAT direct only" if nat and not fallback else "Relay observed",flush=True)
            (root/"revoke").touch()
            time.sleep(4)
            assert log.read_text().count("REVOKED")==2
            assert not re.search(r"[1-3]/3 replies",ping())
            print("Policy revoked",flush=True)
            (root/"disconnect").touch()
            time.sleep(.5)
            (root/"disconnect").unlink()
            (root/"revoke").unlink()
            wait_up()
            assert log.read_text().count("REGISTER")>=4
            if nat and not fallback:assert "RELAY" not in log.read_text()
            print("Both peers reconnected",flush=True)
        except Exception:
            print((root/"client").read_text()[-850:])
            raise
        finally:
            for p in reversed(procs):
                p.terminate()
                try:p.wait(timeout=6)
                except subprocess.TimeoutExpired:p.kill();p.wait()
