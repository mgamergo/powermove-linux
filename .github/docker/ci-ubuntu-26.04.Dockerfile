FROM mirror.gcr.io/library/ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH="/opt/cargo/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

RUN apt-get update && \
    apt-get install --yes --no-install-recommends \
      ca-certificates curl git jq python3 rustup unzip xz-utils zstd \
      build-essential pkg-config clang libclang-dev libpipewire-0.3-dev cmake \
      libdbus-1-dev dbus-x11 gnome-keyring libsecret-tools \
      libavcodec-dev libavformat-dev libavutil-dev libswscale-dev ffmpeg \
      libdav1d-dev libopenexr-dev libturbojpeg0-dev \
      libasound2-dev libfontconfig1-dev fonts-dejavu-core \
      libwayland-dev libxcb1-dev libxcb-xkb-dev \
      libxkbcommon-dev libxkbcommon-x11-dev \
      libvulkan1 mesa-vulkan-drivers vulkan-tools && \
    rm -rf /var/lib/apt/lists/*

# Rust 1.96.1 with clippy in a shared, world-readable location so the unprivileged `ci` user can use it.
RUN mkdir -p /opt/rustup /opt/cargo && \
    rustup toolchain install 1.96.1 --profile minimal --component clippy && \
    rustup default 1.96.1 && \
    chmod -R a+rX /opt/rustup /opt/cargo

# Node 22.24.0 (with stripTypeScriptTypes) and Bun 1.4.4 (lockfileVersion 2).
RUN curl -fsSL https://nodejs.org/dist/v22.24.0/node-v22.24.0-linux-x64.tar.xz \
      | tar -xJ -C /usr/local --strip-components=1 && \
    curl -fsSL -o /tmp/bun.zip https://github.com/oven-sh/bun/releases/download/bun-v1.4.4/bun-linux-x64.zip && \
    unzip -q /tmp/bun.zip -d /tmp/bun && \
    install -m 0755 /tmp/bun/bun-linux-x64/bun /usr/local/bin/bun && \
    rm -rf /tmp/bun /tmp/bun.zip && \
    node --version && bun --version && rustc --version && cargo clippy --version

# Content-addressed mtime sync so Cargo reuses cached/snapshot fingerprints for
# unchanged files after a fresh shallow checkout, while always recompiling any
# file whose bytes differ.
RUN cat <<'PY' > /usr/local/bin/cargo-mtime-sync
#!/usr/bin/env python3
import hashlib, json, os, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

def tracked_files(root):
    raw = subprocess.check_output(["git", "ls-files", "-z"], cwd=root)
    return [p.decode("utf-8", "surrogateescape") for p in raw.split(b"\0") if p]

def hash_file(full_path):
    h = hashlib.sha256()
    with open(full_path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()

def cmd_save(root, manifest_path):
    files = tracked_files(root)
    def entry(rel):
        full = os.path.join(root, rel)
        try:
            st = os.lstat(full)
            if not os.path.isfile(full) or os.path.islink(full):
                return None
            return rel, [hash_file(full), st.st_mtime_ns]
        except OSError:
            return None
    out = {}
    with ThreadPoolExecutor(max_workers=os.cpu_count() or 4) as ex:
        for res in ex.map(entry, files):
            if res is not None:
                out[res[0]] = res[1]
    os.makedirs(os.path.dirname(os.path.abspath(manifest_path)), exist_ok=True)
    with open(manifest_path, "w") as f:
        json.dump(out, f, separators=(",", ":"))
    print(f"cargo-mtime-sync: saved {len(out)} file hashes to {manifest_path}")

def cmd_restore(root, manifest_path):
    if not os.path.isfile(manifest_path):
        print(f"cargo-mtime-sync: no manifest at {manifest_path}, skipping")
        return
    with open(manifest_path) as f:
        manifest = json.load(f)
    files = tracked_files(root)
    def check_and_set(rel):
        rec = manifest.get(rel)
        if rec is None:
            return 0
        full = os.path.join(root, rel)
        try:
            if not os.path.isfile(full) or os.path.islink(full):
                return 0
            if hash_file(full) == rec[0]:
                os.utime(full, ns=(rec[1], rec[1]))
                return 1
        except OSError:
            pass
        return 0
    with ThreadPoolExecutor(max_workers=os.cpu_count() or 4) as ex:
        restored = sum(ex.map(check_and_set, files))
    print(f"cargo-mtime-sync: restored exact mtime on {restored}/{len(files)} tracked files")

if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("save", "restore"):
        sys.exit("usage: cargo-mtime-sync <save|restore> <manifest.json>")
    root = subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip()
    if sys.argv[1] == "save":
        cmd_save(root, sys.argv[2])
    else:
        cmd_restore(root, sys.argv[2])
PY
RUN chmod 0755 /usr/local/bin/cargo-mtime-sync
