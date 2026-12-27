"""Build the Windows ZIP from an allowlist. Python 3.11+, Windows x64, Rust MSVC."""
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import tomllib
import zipfile

ROOT=Path(__file__).resolve().parents[1]
os.chdir(ROOT)
VERSION=tomllib.loads(Path("Cargo.toml").read_text("utf8"))["package"]["version"]
TAG="v"+VERSION
TARGET=Path(os.environ.get("CARGO_TARGET_DIR","target")).resolve()
OUTPUT=Path(os.environ.get("JOBDELIVER_RELEASE_DIR","dist")).resolve()
CARGO=Path(os.environ.get("CARGO_HOME",Path.home()/".cargo")).resolve()
PLATFORM="x86_64-pc-windows-msvc"

def check_version():
    if os.environ.get("GITHUB_REF_TYPE")=="tag" and os.environ["GITHUB_REF_NAME"]!=TAG:
        raise ValueError("Tag must match Cargo.toml")
    if json.loads(Path("extension/manifest.json").read_text("utf8"))["version"]!=VERSION:
        raise ValueError("Extension version mismatch")
    versions=set(re.findall(r'ext_version:\s*"([^"]+)"',Path("extension/content.js").read_text("utf8")))
    if versions!={VERSION} or TAG not in Path("web/index.html").read_text("utf8"):
        raise ValueError("Update content.js and console version together")
    if os.name!="nt" or "host: "+PLATFORM not in subprocess.check_output(["rustc","-vV"]).decode():
        raise RuntimeError("Use the Windows x64 MSVC host")

def notices():
    meta=json.loads(subprocess.check_output(["cargo","metadata","--locked","--format-version","1",
                                            "--filter-platform",PLATFORM]))
    grouped={}
    lines=["JobDeliver "+TAG+" | Windows x64", "SQLite (bundled) is in the public domain. https://sqlite.org/copyright.html",
           "No platform affiliation. No third-party city database included.",
           "Rust dependency licenses for this build, including build dependencies:\n"]
    for pkg in sorted(meta["packages"],key=lambda p:(p["name"],p["version"])):
        if not pkg["source"]:continue
        name=pkg["name"]+" "+pkg["version"]
        lines.append(name+" | "+str(pkg["license"])+" | https://crates.io/crates/"+pkg["name"]+"/"+pkg["version"])
        files=[f for f in Path(pkg["manifest_path"]).parent.iterdir() if f.is_file()
               and f.name.lower().startswith(("license","notice","copying"))]
        if not files:raise ValueError("License review required: "+name)
        for f in sorted(files):
            text=f.read_text("utf8").strip()
            grouped.setdefault(text,[]).append(name+" / "+f.name)
    for text,refs in grouped.items():
        lines.extend(["","="*64,*refs,"",text])
    return "\n".join(lines)+"\n"

def set_icon(exe):
    # Windows accepts a PNG as an RT_ICON entry. Edit only the distribution copy.
    png=Path("assets/jobdeliver.png").read_bytes()
    if struct.unpack(">II",png[16:24])!=(128,128): raise ValueError("Expected 128px icon")
    group=struct.pack("<HHHBBBBHHIH",0,1,1,128,128,0,0,1,32,len(png),1)
    k=ctypes.WinDLL("kernel32",use_last_error=True)
    ptr=ctypes.c_void_p
    k.BeginUpdateResourceW.argtypes=[ctypes.c_wchar_p,ctypes.c_int]
    k.BeginUpdateResourceW.restype=ptr
    k.UpdateResourceW.argtypes=[ptr,ptr,ptr,ctypes.c_ushort,ctypes.c_char_p,ctypes.c_uint]
    k.EndUpdateResourceW.argtypes=[ptr,ctypes.c_int]
    handle=k.BeginUpdateResourceW(str(exe),0)
    if not handle:raise ctypes.WinError(ctypes.get_last_error())
    for kind,content in [(3,png),(14,group)]:
        if not k.UpdateResourceW(handle,kind,1,0,content,len(content)):
            err=ctypes.get_last_error()
            k.EndUpdateResourceW(handle,1)
            raise ctypes.WinError(err)
    if not k.EndUpdateResourceW(handle,0):raise ctypes.WinError(ctypes.get_last_error())

def build():
    check_version()
    flags=["--remap-path-prefix="+str(path)+"="+alias for path,alias in
           [(CARGO,"/cargo"),(ROOT,"/src"),(TARGET,"/target")]]
    os.environ["CARGO_ENCODED_RUSTFLAGS"]="\x1f".join(flags)
    for cmd in ["test","build"]:
        subprocess.run(["cargo",cmd,"--locked","--release"],check=True)
    OUTPUT.mkdir(parents=True,exist_ok=True)
    name="JobDeliver-"+TAG+"-windows-x64.zip"
    with tempfile.TemporaryDirectory(dir=TARGET) as tmp:
        binary=Path(tmp)/"JobDeliver.exe"
        shutil.copyfile(TARGET/"release/boss-deliver.exe",binary)
        set_icon(binary)
        content=binary.read_bytes()
        for path in [CARGO,ROOT,TARGET,Path.home()]:
            for variant in (str(path),path.as_posix()):
                if any(variant.encode(enc).lower() in content.lower() for enc in ("utf8","utf-16le")):
                    raise ValueError("Found a local path in executable")
        with zipfile.ZipFile(Path(tmp)/name,"w",compression=zipfile.ZIP_DEFLATED) as z:
            z.write(binary,binary.name)
            for f in ["LICENSE","PRIVACY.md","SECURITY.md"]:
                z.write(f,f)
            z.write("docs/使用说明.md","使用说明.md")
            z.writestr("NOTICE.txt",notices())
        subprocess.run([os.sys.executable,"tests/installation.py",str(Path(tmp)/name)],check=True)
        shutil.copyfile(Path(tmp)/name,OUTPUT/name)
    digest=hashlib.sha256((OUTPUT/name).read_bytes()).hexdigest()
    (OUTPUT/(name+".sha256")).write_text(digest+"  "+name+"\n",encoding="ascii",newline="\n")
    print(name,digest)

if __name__=="__main__":build()
