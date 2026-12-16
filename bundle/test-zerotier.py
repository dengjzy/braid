"""Opt-in Linux acceptance using two dedicated, offline test identities."""
from pathlib import Path
import sys, subprocess, tempfile, time, yaml, shutil, os, re, ipaddress
app = Path(sys.argv[1]).resolve() / "bin/braid"
network = os.environ["ZT_TEST_NET"]
count = int(os.environ.get("ZT_TEST_COUNT", "3"))
assert 1 <= count <= 30
state = Path(os.environ["ZT_TEST_DIR"])
ips = [ipaddress.IPv4Address(value) for value in sys.argv[2:]]
assert len(ips)==2 and ips[0]!=ips[1]
assert not (app.parent / "libzt.so").exists()
def run(*args):
    return subprocess.check_output([app,*args], text=True, timeout=20+5*count).strip()
with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    configs=[root/name/"braid.yaml" for name in ("alpha","beta")]
    invites=[]
    for c in configs:
        run("init","--name",c.parent.name,"--config",c)
        invites.append(run("invite","--config",c,"--endpoint","127.0.0.1:7733").splitlines()[-1])
    processes=[]
    with (root/"log").open("w") as log:
        try:
            for i,c in enumerate(configs):
                run("join",invites[1-i],"--config",c)
                data=yaml.safe_load(c.read_text())
                data["drivers"]={"direct":{"enabled":False},"zerotier":{"network_id":network}}
                if os.environ.get("ZT_FORCE_RELAY")=="1":
                    data["drivers"]["zerotier"]["driver_config"]={"relay_only":True}
                for peer in data["peers"].values():
                    peer.pop("static_direct",None)
                    peer["underlay"]={"zerotier":[f"{ips[1-i]}:7733"]}
                c.write_text(yaml.safe_dump(data))
                folder=c.parent/"state/zerotier"
                folder.mkdir(parents=True,exist_ok=True)
                shutil.copy((state if i==0 else state/"b")/"identity.secret",folder)
                processes.append(subprocess.Popen([app,"up","--no-ui","--no-tun","--config",c,"--admin-sock",c.parent/"admin"],stdout=log,stderr=log))
            for _ in range(75):
                time.sleep(1)
                assert all(p.poll() is None for p in processes)
                if all((c.parent/"admin").exists() and "primary" in run("status","--admin-sock",c.parent/"admin") for c in configs):
                    break
            failures=[]
            for i,c in enumerate(configs):
                result=run("ping",configs[1-i].parent.name,"--count",str(count),"--admin-sock",c.parent/"admin")
                print(result,flush=True)
                for path in ("zerotier/", "fused"):
                    if not re.search(rf"{path}.*\b{count}/{count} replies",result):
                        failures.append((c.parent.name,path))
                pid=processes[i].pid
                assert "libzt" not in Path(f"/proc/{pid}/maps").read_text()
                assert not Path(f"/proc/{pid}/task/{pid}/children").read_text().strip()
            assert not failures, failures
            print("ZeroTier-only Braid traffic confirmed. No libzt mapped.")
        except Exception:
            print((root/"log").read_text()[-800:])
            raise
        finally:
            for p in processes:
                p.terminate()
                try:p.wait(timeout=6)
                except subprocess.TimeoutExpired:p.kill();p.wait()
