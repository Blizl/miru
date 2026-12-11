#!/usr/bin/env python3
"""Gate 2 Challenger empirical adversarial & boundary probes for FaceUnlock.

Runs in an isolated temporary directory without touching /dev/video0,
/etc/pam.d/, /usr/share/omarchy/, ~/.config/, or glanced.service.
"""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
REL_DAEMON = REPO_ROOT / "target" / "release" / "faceunlockd"
REL_PAM = REPO_ROOT / "target" / "release" / "libpam_faceunlock.so"
DBG_DAEMON = REPO_ROOT / "target" / "debug" / "faceunlockd"
DBG_CLI = REPO_ROOT / "target" / "debug" / "faceunlock"
PAM_HARNESS = REPO_ROOT / "crates" / "face-pam" / "c_harness" / "pam_harness"
MODELS_DIR = REPO_ROOT / "benchmarks" / "assets" / "models"

sys.path.insert(0, str(REPO_ROOT / "tests"))
import e2e_helper  # noqa: E402

TEST_USER = os.environ.get("USER") or os.getlogin()
RESULTS: list[dict[str, Any]] = []


def record(name: str, passed: bool, detail: str) -> None:
    status = "PASS" if passed else "FAIL"
    print(f"[{status}] {name}: {detail}", flush=True)
    RESULTS.append({"name": name, "passed": passed, "detail": detail})


def start_daemon(
    bin_path: pathlib.Path,
    cfg_path: pathlib.Path,
    sock_dir: pathlib.Path,
    log_path: pathlib.Path,
) -> subprocess.Popen[bytes]:
    log_f = open(log_path, "wb")
    proc = subprocess.Popen(
        [str(bin_path), "--config", str(cfg_path)],
        stdout=log_f,
        stderr=subprocess.STDOUT,
    )
    proc._log_f = log_f  # type: ignore[attr-defined]
    e2e_helper.wait_for_sockets(sock_dir, timeout=15.0)
    return proc


def stop_daemon(proc: subprocess.Popen[bytes] | None) -> None:
    if proc is None:
        return
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3.0)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=2.0)
    log_f = getattr(proc, "_log_f", None)
    if log_f is not None:
        log_f.close()


def read_rss_kb(pid: int) -> int:
    for line in pathlib.Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("VmRSS:"):
            return int(line.split()[1])
    return -1


def rpc(sock_path: pathlib.Path, obj: dict[str, Any], timeout: float = 8.0) -> dict[str, Any]:
    return e2e_helper.send_unix_json(sock_path, obj, timeout=timeout)


def raw_send(
    sock_path: pathlib.Path,
    data: bytes,
    shutdown_wr: bool = True,
    read_timeout: float = 2.0,
) -> tuple[bool, bytes]:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(read_timeout)
        s.connect(str(sock_path))
        if data:
            s.sendall(data)
        if shutdown_wr:
            try:
                s.shutdown(socket.SHUT_WR)
            except OSError:
                pass
        chunks = []
        while True:
            try:
                c = s.recv(4096)
                if not c:
                    break
                chunks.append(c)
                if b"\n" in c:
                    break
            except socket.timeout:
                return False, b"".join(chunks)
        return True, b"".join(chunks)


def probe_protocol_and_sockets(tmp: pathlib.Path) -> None:
    pdir = tmp / "p1_rel"
    (pdir / "sock").mkdir(parents=True)
    (pdir / "templates").mkdir(parents=True)
    os.chmod(pdir / "sock", 0o755)
    os.chmod(pdir / "templates", 0o700)
    mkey = pdir / "master.key"
    mkey.write_bytes(os.urandom(32))
    os.chmod(mkey, 0o400)
    cfg = pdir / "config.toml"
    e2e_helper.write_test_config(
        REPO_ROOT,
        cfg,
        pdir / "sock",
        pdir / "templates",
        mkey,
        MODELS_DIR,
        device="/dev/nonexistent_probe_video99",
    )
    daemon = start_daemon(REL_DAEMON, cfg, pdir / "sock", pdir / "daemon.log")
    try:
        for sname in ("auth.sock", "ctl.sock", "ui.sock"):
            sp = pdir / "sock" / sname
            ok, out = raw_send(sp, b"{bad json\n")
            record(f"1a.{sname}.malformed_json", ok and b"invalid_json" in out, f"out={out!r}")

            ok, out = raw_send(sp, b'{"verb":"status"', shutdown_wr=True)
            record(
                f"1a.{sname}.partial_eof",
                ok and (b"invalid_json" in out or b"invalid_request" in out),
                f"out={out!r}",
            )

            ok, out = raw_send(sp, b"", shutdown_wr=True)
            record(f"1a.{sname}.empty_eof", ok and daemon.poll() is None, f"out={out!r}")

            big_line = b'{"verb":"' + b"A" * 32768 + b'"}\n'
            ok, out = raw_send(sp, big_line)
            record(
                f"1a.{sname}.oversized_32k_nl",
                ok and (b"invalid_request" in out or b"line_too_large" in out),
                f"out={out!r}",
            )

        # Bounded-memory probe against non-newline flood (8 MiB) on each socket
        for sname in ("auth.sock", "ctl.sock", "ui.sock"):
            sp = pdir / "sock" / sname
            rss_before = read_rss_kb(daemon.pid)
            got_resp = b""
            sent_bytes = 0
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(2.0)
                s.connect(str(sp))
                chunk = b"A" * 65536
                try:
                    for _ in range(128):
                        s.sendall(chunk)
                        sent_bytes += len(chunk)
                except OSError:
                    pass
                rss_during = read_rss_kb(daemon.pid)
                try:
                    s.settimeout(0.5)
                    got_resp = s.recv(4096)
                except OSError:
                    pass
            rss_delta_kb = rss_during - rss_before
            record(
                f"1a.{sname}.bounded_no_newline_8mb",
                rss_delta_kb < 2048 and len(got_resp) > 0,
                f"sent={sent_bytes}B rss_delta={rss_delta_kb}KB resp={got_resp!r}",
            )

        r_sshd = rpc(
            pdir / "sock" / "auth.sock",
            {
                "verb": "authenticate",
                "payload": {"user": TEST_USER, "service": "sshd", "flash_capable": False},
            },
        )
        record(
            "1d.auth_service_sshd_denied",
            r_sshd.get("ok") is False
            and r_sshd.get("payload", {}).get("outcome") == "permission_denied",
            f"resp={r_sshd}",
        )
        r_root = rpc(
            pdir / "sock" / "auth.sock",
            {
                "verb": "authenticate",
                "payload": {
                    "user": "root",
                    "service": "omarchy-lock-password",
                    "flash_capable": False,
                },
            },
        )
        record(
            "1d.auth_user_root_denied",
            r_root.get("ok") is False
            and r_root.get("payload", {}).get("outcome") == "permission_denied",
            f"resp={r_root}",
        )
    finally:
        stop_daemon(daemon)

    # Debug test-camera probes for prewarm & flash_ack spoofing
    pdir2 = tmp / "p1_dbg"
    (pdir2 / "sock").mkdir(parents=True)
    (pdir2 / "templates").mkdir(parents=True)
    os.chmod(pdir2 / "sock", 0o755)
    os.chmod(pdir2 / "templates", 0o700)
    mkey2 = pdir2 / "master.key"
    mkey2.write_bytes(os.urandom(32))
    os.chmod(mkey2, 0o400)

    fix = e2e_helper.prepare_fixtures(REPO_ROOT, pdir2 / "fixtures")
    seqs = pathlib.Path(fix["sequences_dir"])
    flash_assets = pathlib.Path(fix["flash_assets_dir"])
    active_seq = pdir2 / "active_seq"
    active_seq.symlink_to(seqs / "enroll")

    cfg2 = pdir2 / "config.toml"
    e2e_helper.write_test_config(
        REPO_ROOT,
        cfg2,
        pdir2 / "sock",
        pdir2 / "templates",
        mkey2,
        MODELS_DIR,
        test_sequence_dir=active_seq,
        flash_mode="required",
        flash_step_ms=200,
        flash_tail_ms=200,
    )
    daemon2 = start_daemon(DBG_DAEMON, cfg2, pdir2 / "sock", pdir2 / "daemon.log")
    try:
        subprocess.run(
            [str(DBG_CLI), "--config", str(cfg2), "enroll", "--user", TEST_USER, "--captures", "5"],
            check=True,
            stdout=subprocess.DEVNULL,
        )

        r_pw_unknown = rpc(
            pdir2 / "sock" / "ctl.sock",
            {"verb": "prewarm", "payload": {"reason": "resume"}},
        )
        record(
            "1c.prewarm_unknown_lock_state",
            r_pw_unknown.get("ok") is False and r_pw_unknown.get("error") == "session_unlocked",
            f"resp={r_pw_unknown}",
        )

        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as ui1:
            ui1.settimeout(5.0)
            ui1.connect(str(pdir2 / "sock" / "ui.sock"))
            ui1.sendall(
                (json.dumps({"verb": "lock_state", "payload": {"locked": False}}) + "\n").encode()
            )
            ui1.recv(4096)
            ui1.sendall(
                (json.dumps({"verb": "prewarm", "payload": {"reason": "lid_open"}}) + "\n").encode()
            )
            r_pw_f = json.loads(ui1.recv(4096).decode().splitlines()[0])
            record(
                "1c.prewarm_locked_false",
                r_pw_f.get("ok") is False and r_pw_f.get("error") == "session_unlocked",
                f"resp={r_pw_f}",
            )

        # Abrupt SIGKILL of ui.sock client holding lock_state=true while prewarmed
        child_script = (
            "import json,socket,sys,time;"
            "s=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM);"
            "s.connect(sys.argv[1]);"
            "s.sendall((json.dumps({'verb':'subscribe','payload':{'user':sys.argv[2]}})+'\\n').encode());"
            "s.sendall((json.dumps({'verb':'lock_state','payload':{'locked':True}})+'\\n').encode());"
            "s.sendall((json.dumps({'verb':'prewarm','payload':{'reason':'lid_open'}})+'\\n').encode());"
            "b=b'';"
            "\nwhile b.count(b'\\n')<3: b+=s.recv(4096)\n"
            "print('READY',flush=True);time.sleep(60)"
        )
        child = subprocess.Popen(
            [sys.executable, "-c", child_script, str(pdir2 / "sock" / "ui.sock"), TEST_USER],
            stdout=subprocess.PIPE,
            text=True,
        )
        assert child.stdout is not None and child.stdout.readline().strip() == "READY"
        child.kill()
        child.wait()
        st_after: dict[str, Any] = {}
        deadline = time.monotonic() + 1.0
        while time.monotonic() < deadline:
            st_after = rpc(pdir2 / "sock" / "ctl.sock", {"verb": "status", "payload": {}})
            if st_after["payload"]["state"] == "idle" and st_after["payload"]["locked"] is False:
                break
            time.sleep(0.02)
        r_pw_post = rpc(
            pdir2 / "sock" / "ctl.sock",
            {"verb": "prewarm", "payload": {"reason": "resume"}},
        )
        record(
            "1c.prewarm_teardown_on_ui_sigkill",
            st_after.get("payload", {}).get("state") == "idle"
            and st_after.get("payload", {}).get("locked") is False
            and r_pw_post.get("error") == "session_unlocked",
            f"after={st_after} post={r_pw_post}",
        )

        # flash_ack spoofing probes
        active_seq.unlink()
        active_seq.symlink_to(seqs / "bonafide_flash")
        e2e_helper.reset_bonafide_frames(seqs / "bonafide_flash", flash_assets)

        spoof_results: dict[str, Any] = {}
        ready_ev = threading.Event()
        done_ev = threading.Event()

        def ui_legit() -> None:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s1:
                s1.settimeout(8.0)
                s1.connect(str(pdir2 / "sock" / "ui.sock"))
                s1.sendall(
                    (json.dumps({"verb": "subscribe", "payload": {"user": TEST_USER}}) + "\n").encode()
                )
                s1.sendall(
                    (json.dumps({"verb": "lock_state", "payload": {"locked": True}}) + "\n").encode()
                )
                s1.sendall(
                    (json.dumps({"verb": "display_ready", "payload": {"ready": True}}) + "\n").encode()
                )
                buf = b""
                acks = 0
                while acks < 3:
                    buf += s1.recv(4096)
                    while b"\n" in buf:
                        ln, buf = buf.split(b"\n", 1)
                        if json.loads(ln).get("ok"):
                            acks += 1
                ready_ev.set()

                while not done_ev.is_set():
                    while b"\n" not in buf:
                        c = s1.recv(4096)
                        if not c:
                            return
                        buf += c
                    while b"\n" in buf:
                        ln, buf = buf.split(b"\n", 1)
                        msg = json.loads(ln)
                        if msg.get("event") == "flash_challenge":
                            cid = int(msg["challenge_id"])
                            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s2:
                                s2.settimeout(3.0)
                                s2.connect(str(pdir2 / "sock" / "ui.sock"))
                                s2.sendall(
                                    (
                                        json.dumps(
                                            {
                                                "verb": "flash_ack",
                                                "payload": {"challenge_id": cid, "step_idx": 0},
                                            }
                                        )
                                        + "\n"
                                    ).encode()
                                )
                                spoof_results["second_conn"] = json.loads(
                                    s2.recv(4096).decode().splitlines()[0]
                                )

                            for pl in [
                                {"challenge_id": cid + 999, "step_idx": 0},
                                {"challenge_id": cid, "step_idx": 1},
                                {"challenge_id": cid, "step_idx": 0},
                                {"challenge_id": cid, "step_idx": 0},
                            ]:
                                s1.sendall(
                                    (json.dumps({"verb": "flash_ack", "payload": pl}) + "\n").encode()
                                )
                            replies = []
                            t_end = time.monotonic() + 3.0
                            while len(replies) < 4 and time.monotonic() < t_end:
                                while b"\n" not in buf:
                                    buf += s1.recv(4096)
                                while b"\n" in buf:
                                    l2, buf = buf.split(b"\n", 1)
                                    m2 = json.loads(l2)
                                    if "ok" in m2:
                                        replies.append(m2)
                            spoof_results["conn1"] = replies
                            s1.sendall(
                                (
                                    json.dumps(
                                        {
                                            "verb": "flash_ack",
                                            "payload": {"challenge_id": cid, "step_idx": 1},
                                        }
                                    )
                                    + "\n"
                                ).encode()
                            )
                        elif msg.get("event") == "state" and msg.get("state") in (
                            "unlocked",
                            "failed",
                            "idle",
                        ):
                            return

        t_ui = threading.Thread(target=ui_legit, daemon=True)
        t_ui.start()
        assert ready_ev.wait(timeout=5.0)
        _ = rpc(
            pdir2 / "sock" / "auth.sock",
            {
                "verb": "authenticate",
                "payload": {
                    "user": TEST_USER,
                    "service": "omarchy-lock-password",
                    "flash_capable": True,
                },
            },
            timeout=8.0,
        )
        done_ev.set()
        t_ui.join(timeout=5.0)

        r2 = spoof_results.get("second_conn", {})
        c1 = spoof_results.get("conn1", [])
        record(
            "1b.flash_ack_second_conn_rejected",
            r2.get("ok") is False and r2.get("error") == "connection_mismatch",
            f"resp={r2}",
        )
        record(
            "1b.flash_ack_cid_ooo_dup_rejected",
            len(c1) == 4
            and c1[0].get("error") == "challenge_id_mismatch"
            and c1[1].get("error") == "invalid_step_idx"
            and c1[2].get("ok") is True
            and c1[3].get("error") == "invalid_step_idx",
            f"replies={c1}",
        )
    finally:
        stop_daemon(daemon2)


def probe_pam_security(tmp: pathlib.Path) -> None:
    pdir = tmp / "p2_pam"
    pam_d = pdir / "pam.d"
    sock_good_dir = pdir / "sock_good"
    sock_bad_perm = pdir / "sock_777"
    pam_d.mkdir(parents=True)
    sock_good_dir.mkdir(parents=True)
    sock_bad_perm.mkdir(parents=True)
    os.chmod(pam_d, 0o755)
    os.chmod(sock_good_dir, 0o755)
    os.chmod(sock_bad_perm, 0o777)

    s_777 = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s_777.bind(str(sock_bad_perm / "auth.sock"))
    s_777.listen(5)

    s_good = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s_good.bind(str(sock_good_dir / "real.sock"))
    s_good.listen(5)
    (sock_good_dir / "sym.sock").symlink_to(sock_good_dir / "real.sock")

    stalled_sock = sock_good_dir / "stalled.sock"
    s_stall = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s_stall.bind(str(stalled_sock))
    s_stall.listen(5)
    stop_ev = threading.Event()
    held_conns: list[socket.socket] = []

    def stall_server() -> None:
        s_stall.settimeout(0.1)
        while not stop_ev.is_set():
            try:
                conn, _ = s_stall.accept()
                held_conns.append(conn)
            except (socket.timeout, OSError):
                continue

    threading.Thread(target=stall_server, daemon=True).start()

    trickle_sock = sock_good_dir / "trickle.sock"
    s_trickle = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s_trickle.bind(str(trickle_sock))
    s_trickle.listen(5)

    def trickle_server() -> None:
        s_trickle.settimeout(0.1)
        while not stop_ev.is_set():
            try:
                conn, _ = s_trickle.accept()

                def handle(c: socket.socket) -> None:
                    try:
                        c.recv(4096)
                        for _ in range(8):
                            if stop_ev.is_set():
                                break
                            time.sleep(0.4)
                            c.sendall(b" ")
                    except OSError:
                        pass
                    finally:
                        c.close()

                threading.Thread(target=handle, args=(conn,), daemon=True).start()
            except (socket.timeout, OSError):
                continue

    threading.Thread(target=trickle_server, daemon=True).start()

    authtok_so = pdir / "pam_set_authtok.so"
    authtok_c = pdir / "pam_set_authtok.c"
    authtok_c.write_text(
        "#define PAM_SM_AUTH\n#include <security/pam_modules.h>\n"
        'PAM_EXTERN int pam_sm_authenticate(pam_handle_t *p,int f,int a,const char **v){(void)f;(void)a;(void)v;pam_set_item(p,PAM_AUTHTOK,"s");return PAM_IGNORE;}\n'
        "PAM_EXTERN int pam_sm_setcred(pam_handle_t *p,int f,int a,const char **v){(void)p;(void)f;(void)a;(void)v;return PAM_SUCCESS;}\n"
    )
    subprocess.run(
        ["gcc", "-shared", "-fPIC", "-O2", str(authtok_c), "-o", str(authtok_so), "-lpam"],
        check=True,
    )

    def write_pam(svc: str, mod_args: str, prepend_authtok: bool = False) -> None:
        pre = f"auth optional {authtok_so}\n" if prepend_authtok else ""
        (pam_d / svc).write_text(
            pre
            + f"auth [success=done auth_err=die authinfo_unavail=2 ignore=ignore default=die] {REL_PAM} {mod_args}\n"
            + "auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_IGNORE\n"
            + "auth required /usr/lib/security/pam_deny.so\n"
            + "auth required /usr/lib/security/pam_echo.so PAM_RC_WAS_AUTHINFO_UNAVAIL\n"
            + "auth required /usr/lib/security/pam_deny.so\n"
        )

    write_pam("svc_rhost", f"socket={sock_good_dir}/real.sock allow_user_socket service=svc_rhost")
    write_pam("svc_777", f"socket={sock_bad_perm}/auth.sock allow_user_socket service=svc_777")
    write_pam("svc_sym", f"socket={sock_good_dir}/sym.sock allow_user_socket service=svc_sym")
    write_pam("svc_missing", f"socket={sock_good_dir}/missing.sock allow_user_socket service=svc_missing")
    write_pam("svc_authtok", f"socket={sock_good_dir}/real.sock allow_user_socket service=svc_authtok", prepend_authtok=True)
    write_pam("svc_noallow", f"socket={sock_good_dir}/real.sock service=svc_noallow")
    write_pam("svc_stall", f"socket={stalled_sock} allow_user_socket timeout=1 service=svc_stall")
    write_pam("svc_trickle", f"socket={trickle_sock} allow_user_socket timeout=1 service=svc_trickle")

    try:
        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_rhost", "--user", TEST_USER, "--rhost", "attacker.example.com", "--no-acct", "--no-setcred"],
            capture_output=True, text=True,
        )
        record("2.rhost_remote_rejected", "PAM_RC_WAS_IGNORE" in r.stdout and "FaceUnlock:" not in r.stdout, r.stdout.strip().replace("\n", " | "))

        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_777", "--user", TEST_USER, "--no-acct", "--no-setcred"],
            capture_output=True, text=True,
        )
        record("2.parent_dir_0777_rejected", "PAM_RC_WAS_AUTHINFO_UNAVAIL" in r.stdout, r.stdout.strip().replace("\n", " | "))

        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_sym", "--user", TEST_USER, "--no-acct", "--no-setcred"],
            capture_output=True, text=True,
        )
        record("2.symlink_socket_rejected", "PAM_RC_WAS_AUTHINFO_UNAVAIL" in r.stdout, r.stdout.strip().replace("\n", " | "))

        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_missing", "--user", TEST_USER, "--no-acct", "--no-setcred"],
            capture_output=True, text=True,
        )
        record("2.missing_socket_rejected", "PAM_RC_WAS_AUTHINFO_UNAVAIL" in r.stdout, r.stdout.strip().replace("\n", " | "))

        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_authtok", "--user", TEST_USER, "--no-acct", "--no-setcred"],
            capture_output=True, text=True,
        )
        record("2.pam_authtok_preset_ignore", "PAM_RC_WAS_IGNORE" in r.stdout and "FaceUnlock:" not in r.stdout, r.stdout.strip().replace("\n", " | "))

        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_noallow", "--user", TEST_USER, "--no-acct", "--no-setcred"],
            capture_output=True, text=True,
        )
        record("2.allow_user_socket_omitted_rejected", "PAM_RC_WAS_AUTHINFO_UNAVAIL" in r.stdout, r.stdout.strip().replace("\n", " | "))

        t0 = time.monotonic()
        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_stall", "--user", TEST_USER, "--no-acct", "--no-setcred"],
            capture_output=True, text=True, timeout=5.0,
        )
        dt = time.monotonic() - t0
        record("2.timeout_1s_stalled_socket", "PAM_RC_WAS_AUTHINFO_UNAVAIL" in r.stdout and 0.8 <= dt <= 2.0, f"dt={dt:.2f}s")

        t0 = time.monotonic()
        r = subprocess.run(
            [str(PAM_HARNESS), "--confdir", str(pam_d), "--service", "svc_trickle", "--user", TEST_USER, "--no-acct", "--no-setcred"],
            capture_output=True, text=True, timeout=6.0,
        )
        dt_trickle = time.monotonic() - t0
        record("2.timeout_1s_trickle_socket_bounded", "PAM_RC_WAS_AUTHINFO_UNAVAIL" in r.stdout and dt_trickle <= 1.8, f"dt={dt_trickle:.2f}s")
    finally:
        stop_ev.set()
        for c in held_conns:
            c.close()
        s_777.close()
        s_good.close()
        s_stall.close()
        s_trickle.close()


def probe_biometric_flash_store_installer(tmp: pathlib.Path) -> None:
    import cv2
    import numpy as np

    pdir = tmp / "p3_bio"
    (pdir / "sock").mkdir(parents=True)
    (pdir / "templates").mkdir(parents=True)
    os.chmod(pdir / "sock", 0o755)
    os.chmod(pdir / "templates", 0o700)
    mkey = pdir / "master.key"
    mkey.write_bytes(os.urandom(32))
    os.chmod(mkey, 0o400)

    fix = e2e_helper.prepare_fixtures(REPO_ROOT, pdir / "fixtures")
    seqs = pathlib.Path(fix["sequences_dir"])
    flash_assets = pathlib.Path(fix["flash_assets_dir"])
    active_seq = pdir / "active_seq"
    active_seq.symlink_to(seqs / "enroll")

    cfg = pdir / "config.toml"
    e2e_helper.write_test_config(
        REPO_ROOT, cfg, pdir / "sock", pdir / "templates", mkey, MODELS_DIR,
        test_sequence_dir=active_seq, flash_mode="required", flash_step_ms=150,
        flash_tail_ms=100, max_failures=50,
    )
    daemon = start_daemon(DBG_DAEMON, cfg, pdir / "sock", pdir / "daemon.log")
    try:
        subprocess.run(
            [str(DBG_CLI), "--config", str(cfg), "enroll", "--user", TEST_USER, "--captures", "5"],
            check=True, stdout=subprocess.DEVNULL,
        )
        tmpl_path = pdir / "templates" / f"{TEST_USER}.bin"
        orig_bytes = tmpl_path.read_bytes()

        ct_bad = bytearray(orig_bytes)
        ct_bad[-10] ^= 0x01
        tmpl_path.write_bytes(bytes(ct_bad))
        r_ct = rpc(pdir / "sock" / "auth.sock", {"verb": "authenticate", "payload": {"user": TEST_USER, "service": "omarchy-lock-password", "flash_capable": False}})
        record("3a.tamper_ciphertext_rejected", r_ct.get("payload", {}).get("outcome") == "device_error", f"resp={r_ct}")

        nc_bad = bytearray(orig_bytes)
        nc_bad[14] ^= 0x80
        tmpl_path.write_bytes(bytes(nc_bad))
        r_nc = rpc(pdir / "sock" / "auth.sock", {"verb": "authenticate", "payload": {"user": TEST_USER, "service": "omarchy-lock-password", "flash_capable": False}})
        record("3a.tamper_nonce_rejected", r_nc.get("payload", {}).get("outcome") == "device_error", f"resp={r_nc}")
        tmpl_path.write_bytes(orig_bytes)

        base_jpg = flash_assets / "base.jpg"
        left_jpg = flash_assets / "left_bright.jpg"
        right_jpg = flash_assets / "right_bright.jpg"
        base_img = cv2.imread(str(base_jpg))
        flat_bright = np.clip(base_img.astype(np.float32) + 30.0, 0, 255).astype(np.uint8)
        flat_jpg = pdir / "flat_bright.jpg"
        cv2.imwrite(str(flat_jpg), flat_bright, [cv2.IMWRITE_JPEG_QUALITY, 95])

        def run_flash_probe(name: str, seq_frames_fn: Any) -> dict[str, Any]:
            sdir = pdir / f"seq_{name}"
            sdir.mkdir(parents=True, exist_ok=True)
            fnames = []
            for i in range(20):
                fn = f"f{i:02d}.jpg"
                shutil.copyfile(base_jpg, sdir / fn)
                fnames.append(fn)
            (sdir / "manifest.json").write_text(json.dumps({
                "driver": "uvcvideo", "vendor_id": "32ac", "product_id": "001c",
                "serial": "TEST-CAM-SERIAL-001",
                "mock_sysfs": str(pdir / "fixtures" / "mock_sysfs" / "valid"),
                "frames": fnames, "frame_interval_ms": 40,
            }))
            active_seq.unlink()
            active_seq.symlink_to(sdir)
            ready_ev = threading.Event()
            done_ev = threading.Event()

            def ui_worker() -> None:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                    s.settimeout(8.0)
                    s.connect(str(pdir / "sock" / "ui.sock"))
                    s.sendall((json.dumps({"verb": "subscribe", "payload": {"user": TEST_USER}}) + "\n").encode())
                    s.sendall((json.dumps({"verb": "lock_state", "payload": {"locked": True}}) + "\n").encode())
                    s.sendall((json.dumps({"verb": "display_ready", "payload": {"ready": True}}) + "\n").encode())
                    buf = b""
                    acks = 0
                    while acks < 3:
                        buf += s.recv(4096)
                        while b"\n" in buf:
                            ln, buf = buf.split(b"\n", 1)
                            if json.loads(ln).get("ok"):
                                acks += 1
                    ready_ev.set()
                    while not done_ev.is_set():
                        c = s.recv(4096)
                        if not c:
                            return
                        buf += c
                        while b"\n" in buf:
                            ln, buf = buf.split(b"\n", 1)
                            msg = json.loads(ln)
                            if msg.get("event") == "flash_challenge":
                                seq_frames_fn(s, sdir, int(msg["challenge_id"]), msg["steps"])
                            elif msg.get("event") == "state" and msg.get("state") in ("unlocked", "failed", "idle"):
                                return

            t = threading.Thread(target=ui_worker, daemon=True)
            t.start()
            assert ready_ev.wait(5.0)
            resp = rpc(pdir / "sock" / "auth.sock", {"verb": "authenticate", "payload": {"user": TEST_USER, "service": "omarchy-lock-password", "flash_capable": True}}, timeout=8.0)
            done_ev.set()
            t.join(timeout=5.0)
            return resp

        def fn_both_left(s: socket.socket, sdir: pathlib.Path, cid: int, _steps: Any) -> None:
            for idx in range(2, 20):
                shutil.copyfile(left_jpg, sdir / f"f{idx:02d}.jpg")
            time.sleep(0.03)
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 0}}) + "\n").encode())
            time.sleep(0.18)
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 1}}) + "\n").encode())

        def fn_zero_delta(s: socket.socket, _sdir: pathlib.Path, cid: int, _steps: Any) -> None:
            time.sleep(0.03)
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 0}}) + "\n").encode())
            time.sleep(0.18)
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 1}}) + "\n").encode())

        def fn_flat_photo(s: socket.socket, sdir: pathlib.Path, cid: int, _steps: Any) -> None:
            for idx in range(2, 20):
                shutil.copyfile(flat_jpg, sdir / f"f{idx:02d}.jpg")
            time.sleep(0.03)
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 0}}) + "\n").encode())
            time.sleep(0.18)
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 1}}) + "\n").encode())

        def fn_delayed_outside(s: socket.socket, sdir: pathlib.Path, cid: int, steps: Any) -> None:
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 0}}) + "\n").encode())
            time.sleep(0.18)
            s.sendall((json.dumps({"verb": "flash_ack", "payload": {"challenge_id": cid, "step_idx": 1}}) + "\n").encode())
            time.sleep(0.30)
            src0 = left_jpg if steps[0]["pattern"] == "left_bright" else right_jpg
            for idx in range(12, 20):
                shutil.copyfile(src0, sdir / f"f{idx:02d}.jpg")

        for label, fn in [
            ("3b.a1_both_left_rejected", fn_both_left),
            ("3b.a2_zero_delta_rejected", fn_zero_delta),
            ("3b.b_flat_photo_rejected", fn_flat_photo),
            ("3b.c_delayed_replay_rejected", fn_delayed_outside),
        ]:
            r = run_flash_probe(label, fn)
            record(label, r.get("payload", {}).get("outcome") == "flash_failed", f"resp={r}")
    finally:
        stop_daemon(daemon)

    # Staged installer/uninstaller with existing master.key and custom omarchy-lock-password (no pam_glance.so)
    st_dir = tmp / "p3_stage"
    (st_dir / "etc" / "faceunlock").mkdir(parents=True)
    (st_dir / "etc" / "pam.d").mkdir(parents=True)
    existing_key = b"\xde\xad\xbe\xef" * 8
    (st_dir / "etc" / "faceunlock" / "master.key").write_bytes(existing_key)
    os.chmod(st_dir / "etc" / "faceunlock" / "master.key", 0o400)
    orig_pam_text = "#%PAM-1.0\nauth required pam_unix.so\naccount required pam_unix.so\n"
    (st_dir / "etc" / "pam.d" / "omarchy-lock-password").write_text(orig_pam_text)

    subprocess.run([
        str(REPO_ROOT / "packaging" / "install.sh"),
        "--stage-dir", str(st_dir), "--yes", "--no-build",
        "--build-dir", str(REPO_ROOT / "target" / "release"),
        "--selection", str(REPO_ROOT / "benchmarks" / "selection.json"),
        "--user", TEST_USER,
    ], check=True, stdout=subprocess.DEVNULL)
    subprocess.run([
        str(REPO_ROOT / "packaging" / "uninstall.sh"),
        "--stage-dir", str(st_dir), "--yes", "--user", TEST_USER,
    ], check=True, stdout=subprocess.DEVNULL)
    record(
        "3c.stage_existing_key_and_custom_pam_roundtrip",
        (st_dir / "etc" / "faceunlock" / "master.key").read_bytes() == existing_key
        and (st_dir / "etc" / "pam.d" / "omarchy-lock-password").read_text() == orig_pam_text
        and not (st_dir / "usr" / "bin" / "faceunlockd").exists(),
        "key preserved, custom PAM restored cleanly without pam_glance.so",
    )


def probe_concurrency(tmp: pathlib.Path) -> None:
    p4 = tmp / "p4_conc"
    (p4 / "sock").mkdir(parents=True)
    (p4 / "templates").mkdir(parents=True)
    os.chmod(p4 / "sock", 0o755)
    os.chmod(p4 / "templates", 0o700)
    mkey = p4 / "master.key"
    mkey.write_bytes(os.urandom(32))
    os.chmod(mkey, 0o400)

    fix = e2e_helper.prepare_fixtures(REPO_ROOT, p4 / "fixtures")
    seqs = pathlib.Path(fix["sequences_dir"])
    flash_assets = pathlib.Path(fix["flash_assets_dir"])
    active_seq = p4 / "active_seq"
    active_seq.symlink_to(seqs / "enroll")

    cfg = p4 / "config.toml"
    e2e_helper.write_test_config(
        REPO_ROOT, cfg, p4 / "sock", p4 / "templates", mkey, MODELS_DIR,
        test_sequence_dir=active_seq, flash_mode="off", scan_timeout_ms=3000, no_face_timeout_ms=1000,
    )
    daemon = start_daemon(DBG_DAEMON, cfg, p4 / "sock", p4 / "daemon.log")
    try:
        subprocess.run(
            [str(DBG_CLI), "--config", str(cfg), "enroll", "--user", TEST_USER, "--captures", "5"],
            check=True, stdout=subprocess.DEVNULL,
        )
        active_seq.unlink()
        active_seq.symlink_to(seqs / "bonafide_flash")
        e2e_helper.reset_bonafide_frames(seqs / "bonafide_flash", flash_assets)

        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as ui:
            ui.settimeout(5.0)
            ui.connect(str(p4 / "sock" / "ui.sock"))
            ui.sendall((json.dumps({"verb": "lock_state", "payload": {"locked": True}}) + "\n").encode())
            ui.recv(4096)
            ui.sendall((json.dumps({"verb": "prewarm", "payload": {"reason": "lid_open"}}) + "\n").encode())
            pw = json.loads(ui.recv(4096).decode().splitlines()[0])
            assert pw.get("ok") is True

            results: list[dict[str, Any]] = []
            lock = threading.Lock()
            barrier = threading.Barrier(5)

            def worker() -> None:
                barrier.wait()
                res = rpc(p4 / "sock" / "auth.sock", {"verb": "authenticate", "payload": {"user": TEST_USER, "service": "omarchy-lock-password", "flash_capable": False}}, timeout=15.0)
                with lock:
                    results.append(res)

            threads = [threading.Thread(target=worker) for _ in range(5)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=20.0)
            st_end = rpc(p4 / "sock" / "ctl.sock", {"verb": "status", "payload": {}})
            record(
                "4a.concurrent_5_auth_while_prewarmed",
                len(results) == 5
                and all(r.get("payload", {}).get("outcome") == "unlocked" for r in results)
                and st_end["payload"]["state"] == "idle",
                f"outcomes={[r.get('payload', {}).get('outcome') for r in results]}",
            )
    finally:
        stop_daemon(daemon)


def main() -> int:
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="fu_challenger_"))
    try:
        probe_protocol_and_sockets(tmp)
        probe_pam_security(tmp)
        probe_biometric_flash_store_installer(tmp)
        probe_concurrency(tmp)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    passed = sum(1 for r in RESULTS if r["passed"])
    failed = [r for r in RESULTS if not r["passed"]]
    print(f"\nSUMMARY: {passed}/{len(RESULTS)} passed, {len(failed)} failed", flush=True)
    for f in failed:
        print(f"  FAILED: {f['name']} -> {f['detail']}", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
