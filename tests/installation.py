"""Offline clean install + in-place upgrade. Only touches a temporary private copy."""
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

def ports():
    for _ in range(100):
        with socket.socket() as a,socket.socket() as b:
            a.bind(("127.0.0.1",0))
            p=a.getsockname()[1]
            try:
                b.bind(("127.0.0.1",p-1))
                return p
            except OSError:
                continue
    raise RuntimeError("No free port pair")

def install(folder,source):
    if source.suffix==".zip":
        with zipfile.ZipFile(source) as bundle:
            assert set(bundle.namelist())=={"JobDeliver.exe","LICENSE","NOTICE.txt","使用说明.md","PRIVACY.md","SECURITY.md"}
            bundle.extractall(folder)
    else:
        shutil.copy2(source,folder/"JobDeliver.exe")

def check(source,edge=False):
    with tempfile.TemporaryDirectory(prefix="JobDeliver-") as tmp:
        root=Path(tmp)
        port=ports()
        base="http://127.0.0.1:"+str(port)
        http=urllib.request.build_opener(urllib.request.ProxyHandler({}))
        def request(path,headers=None,data=None):
            req=urllib.request.Request(base+path,headers=headers or {},data=data)
            with http.open(req,timeout=4) as response:
                return response.read().decode()
        def denied(path,headers=None,data=None):
            try:
                request(path,headers,data)
            except urllib.error.HTTPError as e:
                assert e.code==403,e
                return
            raise AssertionError("Expected HTTP 403")
        for upgrade in [False,True]:
            install(root,source)
            proc=subprocess.Popen([str(root/"JobDeliver.exe")],cwd=root,
                env=dict(os.environ,JOBDELIVER_PORT=str(port),JOBDELIVER_NO_OPEN="1"),
                creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
            try:
                for attempt in range(80):
                    if proc.poll() is not None: raise RuntimeError("App exited")
                    try:
                        html=request("/")
                        break
                    except urllib.error.URLError:time.sleep(.1)
                else: raise RuntimeError("App startup timeout")
                token=re.search(r'headers.set\("X-JobDeliver-Token", "([^"]+)"\)',html)[1]
                assert len(token)==44 and 'v'+json.loads((root/'extension/manifest.json').read_text('utf8'))['version'] in html
                headers={"Origin":base,"X-JobDeliver-Token":token,"Content-Type":"application/json"}
                def api(path,obj=None):
                    return json.loads(request("/api/"+path,headers,json.dumps(obj).encode() if obj is not None else None))
                denied("/api/status")
                denied("/api/shutdown",dict(headers,Origin="https://example.invalid"),b"{}")
                denied("/",{"Host":"example.invalid"})
                cfg=api("config")
                assert not cfg['image_path'] and not api("pending-jobs?platform=boss&include_history=true")["jobs"]
                key=(root/".jobdeliver-key").read_bytes()
                assert key in (root/"extension/pairing.js").read_bytes()
                assert not api("status")["connected"]
                if upgrade:
                    assert oldkey==key and token!=oldtoken and cfg["keywords"]=="sample role"
                    denied("/api/config",{"X-JobDeliver-Token":oldtoken})
                else:
                    assert cfg["daily_limit"]==10 and cfg.get("graduation_year") is None
                    oldkey,oldtoken=key,token
                    cfg["keywords"]="sample role"
                    assert api("config",cfg)["ok"]
                    assert not api("upload-resume",{"filename":"fake.png","base64":"dGVzdA=="})["ok"]
                    assert not api("start",{"mode":"deliver","ids":[],"confirmed":False,"config":cfg})["ok"]
                if edge:
                    from playwright.sync_api import sync_playwright
                    ext=str(root/"extension")
                    with sync_playwright() as pw:
                        ctx=pw.chromium.launch_persistent_context(str(root/"browser_profile"),
                            channel="msedge",headless=True,args=["--disable-background-networking",
                            "--disable-extensions-except="+ext,"--load-extension="+ext])
                        try:
                            pg=ctx.new_page()
                            pg.route("**/*",lambda r:r.continue_() if r.request.url.startswith(base+"/") else r.abort())
                            pg.goto(base)
                            pg.locator("#connText").filter(has_text="扩展已连接").wait_for(timeout=12000)
                            assert api("status")["connected"]
                            pg.click("#tabPending")
                            pg.locator("#pendingContainer .empty-state").filter(has_text="暂无符合").wait_for(timeout=5000)
                            assert pg.locator('.job-row').count()==0
                        finally:ctx.close()
                api("shutdown",{})
                proc.wait(timeout=6)
                assert proc.returncode==0
                print("Upgrade" if upgrade else "Clean install","passed", "(paired Edge)" if edge else "")
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=6)

if __name__=="__main__":
    check(Path(sys.argv[1]).resolve(),"--edge" in sys.argv)
