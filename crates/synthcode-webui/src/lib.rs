//! Zero-bundler embedded WebUI served over localhost `127.0.0.1` via `tiny_http` (Apache-2.0).
//!
//! Features:
//! - Persistent streaming SSE endpoint (`GET /api/events`)
//! - Live 24 kHz PCM mono audio endpoint (`GET /api/audio/stream`) with Web Audio API playback
//! - Workspace file listing (`GET /api/files`), health (`GET /api/health`), voices (`GET /api/voices`)
//! - Per-process session token CSRF guard on `POST /api/command`
//! - Provider/mode controls, approval cards, Undo, Stop, and Phonon voice picker

use serde::Serialize;
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use synthcode_channels::{HarnessCommand, HarnessEvent};
use synthcode_config::Config;
use synthcode_voice::catalog;

pub const INDEX_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <meta name="theme-color" content="#03070c" />
  <link rel="icon" type="image/svg+xml" href="/favicon.svg" />
  <title>Synthcode — Workbench</title>
  <style nonce="__SYNTHCODE_NONCE__">
    :root {
      color-scheme: dark;
      /* Spec semantic tokens (§2.1) — literals live only in this palette block. */
      --color-canvas: #03070c;
      --color-surface: #08121c;
      --color-surface-elevated: #0c1a27;
      --color-border: rgba(85,231,255,.16);
      --color-text-primary: #d9f6ff;
      --color-text-muted: #7e9db1;
      --color-accent: #55e7ff;
      --color-info: #9ab7ff;
      --color-success: #63ffc4;
      --color-warning: #ffbd6b;
      --color-error: #ff6683;
      --color-focus: #55e7ff;
      /* Derived/legacy aliases (mapped to semantic tokens) for existing rules. */
      --void: var(--color-canvas);
      --bg: #050a10;
      --panel: var(--color-surface);
      --raised: var(--color-surface-elevated);
      --line: var(--color-border);
      --line-2: rgba(85,231,255,.32);
      --line-hot: rgba(85,231,255,.62);
      --cyan: var(--color-accent);
      --cyan-soft: #a4f4ff;
      --cyan-dim: #28798b;
      --violet: #a988ff;
      --magenta: #ff63cf;
      --amber: var(--color-warning);
      --green: var(--color-success);
      --red: var(--color-error);
      --text: var(--color-text-primary);
      --white: #f2fdff;
      --muted: var(--color-text-muted);
      --dim: #466477;
      --quiet: #5d6874;
      --lime: #c8f169;
      --lime-dim: #a9d94c;
      --blue: var(--color-info);
      --mono: "SFMono-Regular",Consolas,"Liberation Mono",monospace;
      --sans: Inter,ui-sans-serif,system-ui,-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;
    }
    * { box-sizing:border-box; }
    body { margin:0; height:100vh; min-height:520px; overflow:hidden; background:var(--bg); color:var(--text); font:13px/1.5 var(--sans); }
    button,input,select { font:inherit; }
    button { color:inherit; cursor:pointer; }
    .app { display:grid; grid-template-rows:62px 1fr 29px; height:100%; }
    .topbar { display:flex; align-items:center; gap:18px; padding:0 22px; border-bottom:1px solid var(--line); background:#111519; box-shadow:0 8px 26px #0002; z-index:2; }
    .brand { display:flex; align-items:center; gap:10px; min-width:215px; font-weight:700; letter-spacing:.02em; }
    .brand-mark { width:30px; height:30px; display:grid; place-items:center; border-radius:9px; background:linear-gradient(145deg,#dcff8c,#a4d64c); color:#17200e; font-size:16px; box-shadow:0 3px 14px #b8ef5b25; }
    .brand small { display:block; margin-top:-3px; color:var(--muted); font-size:10px; font-weight:500; letter-spacing:.1em; }
    .workspace-name { color:#b6c0b8; font:12px var(--mono); overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
    .top-spacer { flex:1; }
    .live { display:flex; align-items:center; gap:7px; color:#abb7ad; font-size:11px; }
    .dot { width:7px; height:7px; background:var(--lime); border-radius:50%; box-shadow:0 0 11px #c8f16988; }
    .top-actions { display:flex; gap:7px; align-items:center; }
    select,.btn { border:1px solid var(--line); background:var(--raised); border-radius:7px; padding:8px 11px; color:var(--text); }
    select { max-width:142px; font-size:11px; }
    .btn { font-size:11px; transition:background .15s,border-color .15s,transform .15s; }
    .btn:hover { background:#252d35; border-color:#465363; transform:translateY(-1px); }
    .btn.primary { color:#17200e; background:var(--lime); border-color:var(--lime); font-weight:700; }
    .btn.primary:hover { background:#d6ff82; }
    .btn.stop { color:#ffaaa2; }
    .layout { min-height:0; display:grid; grid-template-columns:256px minmax(390px,1fr) 320px; }
    aside,.center { min-height:0; }
    .sidebar { display:flex; flex-direction:column; gap:22px; padding:21px 14px; border-right:1px solid var(--line); background:#111519; overflow:auto; }
    .eyebrow { margin:0 9px 10px; color:#737f8c; font-size:9px; font-weight:700; letter-spacing:.15em; text-transform:uppercase; }
    .project-card { position:relative; margin:0 3px; padding:14px 13px 13px 54px; border:1px solid #303a42; border-radius:10px; background:linear-gradient(135deg,#202a2d,#171d22 74%); }
    .project-card:before { content:"S"; position:absolute; left:13px; top:14px; display:grid; place-items:center; width:29px; height:29px; border:1px solid #62784a; border-radius:8px; color:var(--lime); background:#293522; font:700 13px var(--mono); }
    .project-label { color:var(--muted); font-size:10px; }
    .project-title { margin-top:2px; font-size:13px; font-weight:650; letter-spacing:-.02em; }
    .project-path { margin-top:5px; color:var(--quiet); font:10px var(--mono); overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
    .search { width:calc(100% - 6px); margin:0 3px 7px; padding:9px 10px; border:1px solid #2a323a; border-radius:7px; outline:0; background:#0d1115; color:var(--text); font-size:11px; }
    .search:focus,.prompt:focus { border-color:#778b56; }
    .list { margin:0; padding:0; list-style:none; }
    .list li { display:flex; align-items:center; gap:8px; min-width:0; margin:1px 3px; padding:6px 8px; border-radius:6px; color:#aab4ac; font-size:11px; cursor:pointer; }
    .list li:hover { background:#202831; color:var(--text); }
    .file-icon { width:15px; color:#7f93a5; text-align:center; font:10px var(--mono); }
    .file-name { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
    .voice-line { color:var(--muted); font-size:11px; }
    .voice-line b { color:#d5ded6; font-weight:550; }
    .center { display:flex; flex-direction:column; min-width:0; background-color:#0d1013; background-image:radial-gradient(ellipse at 50% 0%,#19251f88 0%,transparent 55%),linear-gradient(#e7f2ff05 1px,transparent 1px),linear-gradient(90deg,#e7f2ff05 1px,transparent 1px); background-size:auto,36px 36px,36px 36px; }
    .session-head { display:flex; align-items:center; justify-content:space-between; padding:17px 27px 14px; border-bottom:1px solid #252d35; background:#11161aab; }
    .session-title { font-size:14px; font-weight:650; letter-spacing:-.02em; }
    .session-sub { margin-top:2px; color:var(--muted); font-size:10px; }
    .session-meta { display:flex; gap:7px; }
    .tag { padding:5px 9px; border:1px solid #303943; border-radius:99px; color:#a8b4c0; background:#171d22; font-size:9px; letter-spacing:.035em; }
    .feed { flex:1; overflow:auto; padding:24px clamp(18px,6vw,82px); scroll-behavior:smooth; }
    .welcome { max-width:720px; margin:5.5vh auto 0; text-align:center; }
    .welcome-kicker { display:inline-flex; align-items:center; gap:8px; color:#a8ba9d; font:9px var(--mono); letter-spacing:.15em; }
    .welcome-mark { display:grid; width:52px; height:52px; margin:19px auto 0; place-items:center; border:1px solid #536a45; border-radius:16px; background:linear-gradient(145deg,#263622,#19231d); color:var(--lime); font-size:25px; box-shadow:0 10px 38px #99ce4720,inset 0 1px #ffffff12; }
    .welcome h1 { margin:15px 0 9px; font-size:clamp(28px,3vw,39px); line-height:1.13; font-weight:590; letter-spacing:-.055em; }
    .welcome h1 em { color:#c8f169; font-style:normal; }
    .welcome p { margin:0 auto 26px; max-width:490px; color:#929eaa; font-size:12px; line-height:1.75; }
    .suggestions { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); gap:9px; text-align:left; }
    .suggestion { min-height:95px; padding:13px; border:1px solid #2c343b; border-radius:9px; color:#d5dde5; background:linear-gradient(145deg,#1a2025,#14191e); font-size:11px; text-align:left; cursor:pointer; transition:transform .16s,border-color .16s,background .16s; }
    .suggestion:hover { transform:translateY(-2px); border-color:#60744c; background:#20291f; }
    .suggestion .suggestion-icon { display:block; margin-bottom:9px; color:var(--lime); font:15px var(--mono); }
    .suggestion strong { display:block; margin-bottom:3px; font-size:11px; font-weight:630; }
    .suggestion small { display:block; color:#84909a; font-size:9px; line-height:1.45; }
    .welcome-foot { display:flex; justify-content:center; gap:15px; margin-top:18px; color:#75818a; font:9px var(--mono); }
    .welcome-foot span:before { content:"✓"; margin-right:5px; color:#a7d881; }
    .message { max-width:800px; margin:0 auto 20px; animation:appear .18s ease-out; }
    @keyframes appear { from { opacity:0; transform:translateY(4px); } to { opacity:1; transform:none; } }
    .message-head { display:flex; align-items:center; gap:8px; margin-bottom:6px; color:#aab6ab; font-size:10px; }
    .avatar { display:grid; width:20px; height:20px; place-items:center; border-radius:6px; background:#293228; color:var(--lime); font-size:10px; }
    .message.user .avatar { background:#273246; color:var(--blue); }
    .message-body { padding-left:28px; white-space:pre-wrap; overflow-wrap:anywhere; color:#dce4dc; font-size:12px; line-height:1.8; }
    .message.tool .message-body,.message.event .message-body { padding:9px 11px; border:1px solid #2b3540; border-radius:7px; background:#171d23; color:#adb8ae; font:10px/1.6 var(--mono); }
    .message.error .message-body { color:var(--red); }
    .approval { display:none; max-width:760px; margin:0 auto 15px; padding:13px; border:1px solid #78643e; border-radius:9px; background:#211e16; }
    .approval.show { display:block; }
    .approval-title { color:var(--amber); font-weight:650; }
    .approval-preview { max-height:130px; overflow:auto; margin:9px 0; padding:9px; border-radius:6px; background:#171710; color:#c6c3af; white-space:pre-wrap; font:10px/1.5 var(--mono); }
    .approval-actions { display:flex; gap:7px; }
    .composer-wrap { padding:10px clamp(18px,6vw,82px) 23px; background:linear-gradient(transparent,#0d1013 22%); }
    .composer { max-width:800px; margin:auto; padding:10px 11px 9px; border:1px solid #35404a; border-radius:12px; background:linear-gradient(145deg,#1a2025,#14191e); box-shadow:0 16px 48px #0005,0 1px #ffffff08 inset; transition:border-color .15s,box-shadow .15s; }
    .composer:focus-within { border-color:#667b50; box-shadow:0 16px 48px #0005,0 0 0 3px #c8f16913; }
    .prompt { width:100%; min-height:48px; resize:vertical; border:1px solid transparent; outline:0; background:transparent; color:var(--text); padding:5px 7px; font-size:12px; }
    .prompt::placeholder { color:#68736b; }
    .composer-bottom { display:flex; align-items:center; gap:7px; padding:5px 3px 1px; }
    .composer-hint { flex:1; color:var(--quiet); font-size:9px; }
    .icon-btn { width:28px; height:27px; padding:0; border:1px solid var(--line); border-radius:6px; background:#202521; color:#b6c0b7; }
    .inspector { display:flex; flex-direction:column; gap:13px; padding:19px 14px; border-left:1px solid var(--line); background:#111519; overflow:auto; }
    .panel { padding:13px; border:1px solid #2a323a; border-radius:9px; background:linear-gradient(145deg,#191f24,#151a1f); box-shadow:0 5px 18px #0002; }
    .panel-head { display:flex; align-items:center; justify-content:space-between; margin-bottom:10px; }
    .panel-title { color:#d3dbe3; font-size:11px; font-weight:650; }
    .count { color:var(--quiet); font:10px var(--mono); }
    .diff-empty { padding:12px 4px; color:var(--quiet); text-align:center; font-size:10px; }
    .diff-file { margin:8px 0 5px; color:#abb9aa; font:10px var(--mono); }
    .diff-code { max-height:350px; overflow:auto; margin:0; color:#b7c1b6; white-space:pre; font:9px/1.55 var(--mono); }
    .diff-code .add { color:#a7d881; } .diff-code .del { color:#ee8d80; } .diff-code .hunk { color:#87a8e8; }
    .agent-row { padding:8px 0; border-top:1px solid #252b27; }
    .agent-row:first-of-type { border:0; }
    .agent-top { display:flex; justify-content:space-between; color:#c5cec6; font-size:10px; }
    .agent-status { color:var(--lime); font-size:9px; }
    .agent-detail { margin-top:3px; color:var(--muted); font-size:9px; }
    .statusbar { display:flex; align-items:center; gap:14px; padding:0 14px; border-top:1px solid var(--line); background:#111519; color:var(--quiet); font-size:9px; }
    .statusbar .status-live { color:#afc29d; }
    @media(max-width:1050px) { .layout { grid-template-columns:205px minmax(350px,1fr); } .inspector { display:none; } }
    @media(max-width:1050px) { .welcome { margin-top:3vh; } }
    @media(max-width:700px) { body { min-height:0; } .app { grid-template-rows:52px 1fr 25px; } .topbar { padding:0 12px; gap:10px; } .brand { min-width:0; } .brand small,.workspace-name,#mode { display:none; } .live { font-size:7px; gap:4px; } #reconnect-btn { font-size:7px !important; } .layout { grid-template-columns:1fr; } .sidebar { display:flex; } .session-head { padding:13px 15px; } .feed { padding:14px 15px; } .composer-wrap { padding:8px 12px 13px; } .session-meta { display:none; } .welcome { margin-top:2vh; } .welcome-mark { width:40px; height:40px; margin-top:12px; font-size:20px; } .welcome h1 { margin:10px 0 6px; font-size:26px; } .welcome p { margin-bottom:14px; font-size:11px; line-height:1.55; } .suggestions { grid-template-columns:1fr; gap:7px; } .suggestion { min-height:0; padding:9px 10px; } .suggestion .suggestion-icon { float:left; margin:0 10px 0 0; } .welcome-foot { gap:8px; margin-top:10px; font-size:8px; } }
    body { font-family:ui-monospace,"SFMono-Regular",Menlo,Consolas,monospace; background:var(--void); }
    .hud-grid,.hud-vignette,.hud-scanlines { position:fixed; inset:0; pointer-events:none; }
    .hud-grid { z-index:0; background-image:linear-gradient(rgba(80,200,255,.045) 1px,transparent 1px),linear-gradient(90deg,rgba(80,200,255,.045) 1px,transparent 1px); background-size:48px 48px; mask-image:radial-gradient(ellipse at center,#000 22%,transparent 80%); }
    .hud-vignette { z-index:1; box-shadow:inset 0 0 170px 24px #0009; }
    .hud-scanlines { z-index:4; opacity:.3; background:repeating-linear-gradient(to bottom,transparent 0 3px,rgba(120,230,255,.018) 3px 4px); }
    .app { position:relative; z-index:3; grid-template-rows:58px minmax(0,1fr) 23px; gap:9px; padding:10px 13px 8px; }
    .topbar { min-width:0; gap:15px; padding:7px 12px; border:1px solid var(--line); border-radius:3px; background:linear-gradient(100deg,#55e7ff0c,transparent 40%),linear-gradient(260deg,#a988ff0a,transparent 48%),rgba(5,13,22,.88); box-shadow:0 18px 54px #0006; backdrop-filter:blur(16px); }
    .topbar:after { content:""; position:absolute; left:14px; right:14px; bottom:-1px; height:1px; background:linear-gradient(90deg,var(--cyan),transparent 36%,transparent 75%,var(--violet)); opacity:.45; }
    .brand { min-width:190px; gap:10px; }
    .brand-mark { width:35px; height:38px; border-radius:0; clip-path:polygon(50% 0,94% 24%,94% 76%,50% 100%,6% 76%,6% 24%); background:linear-gradient(145deg,var(--cyan),var(--violet)); color:#05101a; box-shadow:0 0 19px #55e7ff55; }
    .brand-name { color:var(--white); font-size:16px; font-weight:700; letter-spacing:.22em; line-height:1; text-shadow:0 0 18px #55e7ff3d; }
    .brand small { margin-top:4px; color:var(--dim); font-size:7px; letter-spacing:.22em; }
    .workspace-name { color:var(--muted); font:9px var(--mono); letter-spacing:.11em; }
    .live { padding-left:13px; border-left:1px solid var(--line); color:var(--muted); font:8px var(--mono); letter-spacing:.11em; text-transform:uppercase; }
    .dot { background:var(--color-success); box-shadow:0 0 9px var(--color-success); }
    .dot[data-state="connecting"], .dot[data-state="reconnecting"] { background:var(--color-warning); box-shadow:0 0 9px var(--color-warning); }
    .dot[data-state="offline"], .dot[data-state="disconnected"] { background:var(--color-error); box-shadow:0 0 9px var(--color-error); }
    .top-actions { gap:6px; }
    select,.btn { border-color:var(--line); border-radius:2px; background:rgba(4,16,27,.84); color:var(--text); font:8px var(--mono); letter-spacing:.08em; }
    select { max-width:142px; padding:8px 9px; }
    .btn { padding:8px 10px; text-transform:uppercase; }
    .btn:hover { background:#55e7ff0d; border-color:var(--line-hot); transform:none; }
    .btn.primary { color:#03131b; background:linear-gradient(135deg,#a4f4ff,#55e7ff); border-color:var(--cyan); box-shadow:0 0 15px #55e7ff24; }
    .btn.primary:hover { color:#001019; background:#c2f7ff; }
    .btn.stop { color:var(--red); }
    .layout { grid-template-columns:minmax(220px,250px) minmax(390px,1fr) minmax(280px,320px); gap:9px; }
    .panel { position:relative; border:1px solid var(--line); border-radius:3px; background:rgba(5,15,25,.86); box-shadow:0 18px 50px #0004; backdrop-filter:blur(14px); }
    .panel:before,.panel:after { content:""; position:absolute; z-index:2; width:9px; height:9px; pointer-events:none; border-color:var(--line-hot); border-style:solid; opacity:.55; }
    .panel:before { top:-1px; left:-1px; border-width:1px 0 0 1px; }
    .panel:after { right:-1px; bottom:-1px; border-width:0 1px 1px 0; }
    .sidebar { gap:18px; padding:13px 11px; border-right:0; background:rgba(5,15,25,.82); overflow-x:hidden; }
    .eyebrow { color:var(--dim); font:8px var(--mono); letter-spacing:.19em; }
    .project-card { border-color:var(--line); border-radius:2px; background:linear-gradient(105deg,#55e7ff0d,transparent 70%),rgba(8,19,30,.8); }
    .project-card:before { border:1px solid var(--line-2); border-radius:1px; color:var(--cyan); background:#55e7ff0b; font-family:var(--mono); }
    .project-label { color:var(--dim); font:8px var(--mono); letter-spacing:.14em; }
    .project-title { color:var(--cyan-soft); letter-spacing:.04em; }
    .project-path { color:var(--dim); }
    .search { border-color:var(--line); border-radius:2px; background:var(--void); color:var(--text); font:9px var(--mono); }
    .search:focus,.prompt:focus { border-color:var(--cyan); }
    .search-key { width:160px; min-width:120px; margin:0; }
    .provider-key-indicator { display:none; color:var(--color-success); font:8px var(--mono); white-space:nowrap; margin-left:4px; }
    .list li { border-radius:1px; color:var(--muted); font:9px var(--mono); }
    .list li:hover { background:#55e7ff0b; color:var(--cyan-soft); }
    .file-icon { color:var(--cyan-dim); }
    .voice-line { color:var(--muted); font:9px/1.7 var(--mono); }
    .voice-line b { color:var(--green); }
    .center { overflow:hidden; background:linear-gradient(180deg,#071421dd,#050b12f2); }
    .session-head { position:relative; padding:14px 18px 11px; border-bottom:1px solid var(--line); background:linear-gradient(90deg,#55e7ff08,transparent 62%),rgba(4,13,22,.62); }
    .session-title { color:var(--white); font:11px var(--mono); letter-spacing:.14em; text-transform:uppercase; }
    .session-sub { color:var(--muted); font:8px var(--mono); letter-spacing:.08em; }
    .tag { border-color:var(--line); border-radius:1px; background:#55e7ff07; color:var(--cyan-soft); font:7px var(--mono); letter-spacing:.12em; }
    .feed { position:relative; z-index:2; padding:17px clamp(15px,4vw,47px); }
    .welcome { max-width:680px; margin:3vh auto 0; }
    .welcome-kicker { color:var(--cyan); font:8px var(--mono); letter-spacing:.24em; }
    .core-metrics { display:grid; grid-template-columns:repeat(4,1fr); width:min(92%,460px); margin:0 auto 15px; border:1px solid var(--line); background:#04101bd9; }
    .core-metrics div { padding:6px 4px 5px; border-right:1px solid #55e7ff12; text-align:center; }
    .core-metrics div:last-child { border-right:0; }
    .core-metrics b { display:block; color:var(--cyan); font:16px var(--mono); }
    .core-metrics div:nth-child(2) b { color:var(--violet); }
    .core-metrics div:nth-child(3) b { color:var(--green); }
    .core-metrics div:nth-child(4) b { color:var(--amber); }
    .core-metrics span { display:block; color:var(--dim); font:6px var(--mono); letter-spacing:.19em; }
    .zero-core { position:relative; width:clamp(112px,14vw,162px); height:auto; aspect-ratio:1; margin:0 auto 13px; filter:drop-shadow(0 0 22px #55e7ff2b); }
    .ring { position:absolute; border:1px solid var(--line-2); border-radius:50%; }
    .ring.one { inset:0; border-top-color:var(--cyan); border-right-color:transparent; animation:spin 14s linear infinite; }
    .ring.two { inset:13%; border-bottom-color:var(--violet); border-left-color:transparent; animation:spin 10s linear infinite reverse; }
    .ring.three { inset:27%; border-top-color:var(--magenta); border-right-color:transparent; opacity:.68; animation:spin 17s linear infinite; }
    .core-diamond { position:absolute; inset:43%; background:linear-gradient(135deg,var(--cyan),var(--violet)); clip-path:polygon(50% 0,100% 50%,50% 100%,0 50%); box-shadow:0 0 30px #55e7ff70; animation:core-breathe 3s ease-in-out infinite; }
    .welcome h1 { margin:9px 0 7px; color:var(--white); font:400 clamp(25px,3vw,34px)/1.08 var(--mono); letter-spacing:.01em; text-shadow:0 0 28px #55e7ff25; }
    .welcome h1 em { color:var(--cyan); }
    .welcome p { max-width:52ch; color:var(--muted); font:10px/1.7 var(--mono); }
    .suggestions { grid-template-columns:repeat(3,minmax(0,1fr)); gap:6px; margin-top:18px; }
    .suggestion { min-height:73px; padding:10px; border:1px solid var(--line); border-radius:2px; background:linear-gradient(130deg,#55e7ff08,transparent 70%),rgba(3,13,23,.85); color:var(--text); font:8px var(--mono); }
    .suggestion:hover { border-color:var(--line-hot); background:#55e7ff0d; color:var(--cyan-soft); transform:translateY(-1px); }
    .suggestion .suggestion-icon { color:var(--cyan); font:13px var(--mono); }
    .suggestion strong { color:var(--cyan-soft); font:8px var(--mono); letter-spacing:.06em; text-transform:uppercase; }
    .suggestion small { color:var(--muted); font:7px/1.45 var(--mono); }
    .welcome-foot { margin-top:13px; color:var(--dim); font:6px var(--mono); letter-spacing:.16em; }
    .welcome-foot span:before { color:var(--green); }
    .activity { display:grid; min-height:42px; margin:0 14px; padding:6px 10px; grid-template-columns:29px minmax(0,1fr) auto auto; gap:9px; border:1px solid var(--line); border-radius:2px; background:linear-gradient(90deg,#55e7ff08,transparent 60%),#030b13; }
    .activity-orb { position:relative; display:block; width:26px; height:26px; }
    .activity-orb .ring-a,.activity-orb .ring-b { position:absolute; inset:2px; border:1px solid var(--line-2); border-radius:50%; }
    .activity-orb .ring-a { border-top-color:var(--cyan); border-right-color:transparent; }
    .activity-orb .ring-b { inset:7px; border-bottom-color:var(--violet); border-left-color:transparent; }
    .activity.busy .ring-a { animation:spin 1.8s linear infinite; }
    .activity.busy .ring-b { animation:spin 1.2s linear infinite reverse; }
    .activity-copy { min-width:0; }
    .activity-kicker { display:flex; flex-wrap:wrap; gap:5px; color:var(--cyan); font:6px var(--mono); letter-spacing:.16em; }
    #action-tool { color:var(--dim); }
    .activity-text { margin-top:2px; color:var(--muted); font:8px var(--mono); white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
    .activity-bars { display:none; align-items:flex-end; gap:2px; height:16px; }
    .activity.busy .activity-bars { display:flex; }
    .activity-bars span { width:2px; height:4px; background:var(--cyan); opacity:.6; animation:equalize .7s ease-in-out infinite alternate; }
    .activity-bars span:nth-child(2) { animation-delay:-.1s; }
    .activity-bars span:nth-child(3) { animation-delay:-.25s; }
    .activity-bars span:nth-child(4) { animation-delay:-.4s; }
    .activity-bars span:nth-child(5) { animation-delay:-.55s; }
    .activity-time { min-width:48px; color:var(--cyan-soft); text-align:right; font:8px var(--mono); }
    .activity-time small { display:block; color:var(--dim); font:6px var(--mono); letter-spacing:.14em; text-transform:uppercase; }
    .activity[data-mode="approval"] { border-color:#ffbd6b66; }
    .activity[data-mode="approval"] .activity-kicker { color:var(--amber); }
    .activity[data-mode="error"] { border-color:#ff668366; }
    .activity[data-mode="error"] .activity-kicker { color:var(--red); }
    .center.busy .zero-core,.center.busy .core-diamond { animation-duration:1.6s; }
    .message { display:grid; grid-template-columns:48px minmax(0,1fr); gap:10px; max-width:800px; margin:0 auto 12px; }
    .message-head { flex-direction:column; align-items:flex-end; justify-content:flex-start; gap:4px; margin:0; padding:3px 8px 0 0; border-right:1px solid var(--line); color:var(--dim); font:6px var(--mono); letter-spacing:.12em; }
    .avatar { width:17px; height:17px; border:1px solid var(--line); border-radius:1px; background:#55e7ff0b; color:var(--cyan); }
    .message.user .avatar { border-color:#ff63cf55; background:#ff63cf0d; color:var(--magenta); }
    .message-body { min-width:0; padding:3px 0 0; color:var(--text); font:10px/1.75 var(--mono); }
    .message.user .message-body { padding:8px 10px; border:1px solid #ff63cf38; border-left:2px solid var(--magenta); background:linear-gradient(90deg,#ff63cf0c,transparent 80%); }
    .message.tool .message-body,.message.event .message-body { padding:8px 10px; border:1px solid var(--line); border-left:2px solid var(--violet); border-radius:2px; background:linear-gradient(130deg,#a988ff0b,transparent 55%),#030b13; color:var(--muted); font:8px/1.6 var(--mono); }
    .message.error .message-body { border-left:2px solid var(--red); color:var(--red); }
    .message.streaming .message-body:after { content:""; display:inline-block; width:6px; height:1em; margin-left:3px; vertical-align:-.15em; background:var(--cyan); box-shadow:0 0 7px var(--cyan); animation:blink 1s steps(1) infinite; }
    .composer-wrap { padding:8px 20px 14px; }
    .composer { max-width:800px; padding:8px 10px 7px; border:1px solid var(--line-2); border-radius:2px; background:rgba(3,10,17,.94); box-shadow:0 0 24px #55e7ff0b inset; }
    .composer:focus-within { border-color:var(--cyan); box-shadow:0 0 0 1px #55e7ff22,0 0 26px #55e7ff10; }
    .prompt { min-height:41px; font:10px/1.6 var(--mono); caret-color:var(--cyan); }
    .prompt::placeholder { color:var(--dim); }
    .composer-hint { color:var(--dim); font:6px var(--mono); letter-spacing:.12em; text-transform:uppercase; }
    .icon-btn { border-color:var(--line); border-radius:2px; background:#55e7ff08; color:var(--cyan); }
    .inspector { gap:10px; padding:12px; border-left:0; background:rgba(5,15,25,.84); overflow-x:hidden; }
    .panel .panel-head { padding-bottom:7px; border-bottom:1px solid var(--line); }
    .panel-title { color:var(--cyan-soft); font:8px var(--mono); letter-spacing:.18em; text-transform:uppercase; }
    .count { color:var(--dim); font:7px var(--mono); letter-spacing:.12em; }
    .panel .diff-empty { padding:13px 4px; color:var(--dim); font:7px/1.7 var(--mono); letter-spacing:.08em; }
    .diff-file { color:var(--cyan-soft); font:8px var(--mono); letter-spacing:.05em; }
    .diff-code { max-width:100%; max-height:270px; overflow:auto; color:var(--text); font:7px/1.55 var(--mono); }
    .agent-row { border-color:var(--line); }
    .agent-top { color:var(--cyan-soft); font:7px var(--mono); text-transform:uppercase; letter-spacing:.08em; }
    .agent-status { color:var(--green); }
    .agent-detail { color:var(--muted); font:7px/1.5 var(--mono); }
    .approval { margin:8px 16px 0; border:1px solid #ffbd6b66; border-left:2px solid var(--amber); border-radius:2px; background:linear-gradient(90deg,#ffbd6b10,transparent 70%),#060d14; box-shadow:0 0 20px #ffbd6b0b inset; }
    .approval-title { color:var(--amber); font:8px var(--mono); letter-spacing:.17em; text-transform:uppercase; }
    .approval-preview { border:1px solid var(--line); border-radius:1px; background:var(--void); color:var(--muted); font:8px/1.55 var(--mono); }
    .statusbar { border:1px solid var(--line); border-radius:2px; background:rgba(5,13,22,.82); color:var(--dim); font:6px var(--mono); letter-spacing:.12em; }
    .statusbar .status-live { color:var(--green); }
    @keyframes spin { to { transform:rotate(360deg); } }
    @keyframes core-breathe { 0%,100% { transform:scale(.88); opacity:.78; } 50% { transform:scale(1.1); opacity:1; } }
    @keyframes blink { 50% { opacity:0; } }
    @keyframes equalize { from { transform:scaleY(.25); } to { transform:scaleY(1); } }
    @media(max-width:1050px) { .layout { grid-template-columns:210px minmax(350px,1fr); } .inspector { display:none; } }
    @media(max-width:700px) { .app { grid-template-rows:50px minmax(0,1fr) 22px; gap:6px; padding:6px; } .topbar { min-height:0; padding:5px 8px; gap:7px; } .brand { min-width:0; } .brand small,.workspace-name,.live,#mode { display:none; } .brand-mark { width:29px; height:32px; } .brand-name { font-size:12px; } .top-actions { gap:4px; flex-wrap:wrap; justify-content:flex-end; } .top-actions select { max-width:105px; padding:7px 5px; font-size:7px; } .top-actions .btn { padding:7px 6px; font-size:7px; } #stop-speech-btn { padding:7px 6px; font-size:7px; } .layout { grid-template-columns:1fr; gap:0; } .inspector { display:none; } .sidebar { max-height:38vh; border-bottom:1px solid var(--line); overflow:auto; } .center { min-height:0; } .session-head { padding:9px 11px; } .feed { padding:10px 11px; } .activity { margin:0 7px; grid-template-columns:23px minmax(0,1fr) auto; gap:6px; min-height:37px; } .activity-orb { width:21px; height:21px; } .activity-time { min-width:39px; } .activity-bars { display:none!important; } .welcome { margin-top:1vh; } .core-metrics { width:100%; margin-bottom:8px; } .core-metrics b { font-size:12px; } .zero-core { width:86px; margin-bottom:7px; } .welcome h1 { margin:6px 0; font-size:21px; } .welcome p { margin-bottom:9px; font-size:8px; line-height:1.45; } .suggestions { grid-template-columns:1fr; gap:4px; margin-top:8px; } .suggestion { min-height:0; padding:6px 8px; } .suggestion .suggestion-icon { display:inline-block; float:left; margin:0 7px 0 0; } .suggestion small { display:inline; margin-left:6px; } .welcome-foot { gap:6px; margin-top:7px; font-size:5px; } .composer-wrap { padding:5px 8px 8px; } .composer { padding:6px 7px; } .prompt { min-height:34px; } .composer-hint { font-size:5px; } .statusbar { padding:0 6px; gap:7px; } .statusbar>span:last-child { display:none; } .message { grid-template-columns:33px minmax(0,1fr); gap:6px; } .message-head { padding-right:5px; } .message-head span:last-child { font-size:5px; } }
    :focus-visible { outline: 2px solid var(--color-focus); outline-offset: 2px; }
    .btn:focus-visible, select:focus-visible, input:focus-visible, textarea:focus-visible, .suggestion:focus-visible { outline: 2px solid var(--color-focus); outline-offset: 2px; }
    .diff-toggle { margin-left:auto; padding:2px 6px; font:7px var(--mono); }
    .diff-file-row { display:flex; align-items:center; gap:8px; }
    .reconnect-btn { padding:2px 6px; border:none; background:transparent; color:inherit; font:inherit; letter-spacing:inherit; text-transform:uppercase; cursor:pointer; }
    .control-row { display:flex; gap:6px; margin-top:8px; flex-wrap:wrap; }
    .search-inline { margin:0; flex:1; min-width:0; }
    .voices-list { margin-top:7px; max-height:105px; overflow:auto; }
    .status-dot-inline { display:inline-block; width:5px; height:5px; margin-right:5px; }
    .statusbar-tail { margin-left:auto; }
    @media(prefers-reduced-motion:reduce) { *,*::before,*::after { animation-duration:.001ms!important; animation-iteration-count:1!important; transition-duration:.001ms!important; scroll-behavior:auto!important; } .hud-scanlines { display:none; } }
  </style>
</head>
<body>
  <div class="hud-grid" aria-hidden="true"></div>
  <div class="hud-vignette" aria-hidden="true"></div>
  <div class="hud-scanlines" aria-hidden="true"></div>
  <div class="app">
    <header class="topbar">
      <div class="brand"><span class="brand-mark">✳</span><span>SYNTHCODE<small>AGENT WORKBENCH</small></span></div>
      <div class="workspace-name" id="workspace-name">WORKSPACE / loading</div>
      <div class="top-spacer"></div>
      <div class="live"><span class="dot" id="connection-dot" data-state="connecting"></span><button class="btn reconnect-btn" id="reconnect-btn" title="Reconnect event stream">Connecting…</button></div>
      <div class="top-actions">
        <select id="provider" aria-label="Provider"><option value="ollama">Ollama</option><option value="llamacpp">llama.cpp</option><option value="vllm">vLLM</option><option value="openai">OpenAI</option><option value="anthropic">Anthropic</option></select>
        <span id="provider-key-indicator" class="provider-key-indicator">· key</span>
        <input id="provider-key" class="search search-key" type="password" placeholder="API key (optional)" aria-label="Provider API key (optional)" />
        <select id="mode" aria-label="Permission mode"><option value="ask">Ask before edits</option><option value="read-only">Read only</option><option value="auto-edit">Auto edit</option><option value="trusted">Trusted</option></select>
        <button class="btn" id="undo-btn" title="Undo last edit">↶ Undo</button>
        <button class="btn" id="stop-speech-btn" title="Stop speech output">Stop speech</button>
        <button class="btn stop" id="stop-btn" title="Cancel turn and stop speech">■ Stop</button>
      </div>
    </header>
    <main class="layout">
      <aside class="sidebar panel">
        <div>
          <div class="eyebrow">Active workspace</div>
          <div class="project-card"><div class="project-label">PROJECT</div><div class="project-title" id="project-title">Synthcode</div><div class="project-path" id="project-path">.</div></div>
        </div>
        <div>
          <div class="eyebrow">Workspace files</div>
          <input class="search" id="file-search" placeholder="⌕  Find a file..." />
          <ul class="list" id="files"></ul>
        </div>
        <div>
          <div class="eyebrow">Voice output</div>
          <div class="voice-line">Selected voice &nbsp;<b id="voice-pill">Zoey</b></div>
          <div class="control-row">
            <button class="btn" id="audio-btn">Enable audio</button>
            <button class="btn" id="mute-btn">Mute</button>
            <button class="btn" id="download-voice-btn">Download voice</button>
          </div>
          <div class="control-row">
            <input class="search search-inline" id="speak-text" placeholder="Text to speak..." />
            <button class="btn" id="speak-btn">Speak</button>
          </div>
          <div class="control-row">
            <button class="btn" id="start-listen-btn">Start listening</button>
            <button class="btn" id="stop-listen-btn">Stop listening</button>
          </div>
          <ul class="list voices-list" id="voices"></ul>
        </div>
        <div>
          <div class="eyebrow">Session</div>
          <div class="control-row">
            <button class="btn" id="new-session-btn">New session</button>
          </div>
          <div class="control-row">
            <input class="search search-inline" id="session-id" placeholder="Session id..." />
            <button class="btn" id="load-session-btn">Load</button>
          </div>
        </div>
      </aside>
      <section class="center panel" id="center">
        <div class="session-head">
          <div><div class="session-title">Live workbench</div><div class="session-sub" id="session-sub">Starting your workspace…</div></div>
          <div class="session-meta"><span class="tag" id="mode-pill">ASK MODE</span><span class="tag" id="model-pill">LOCAL-FIRST</span></div>
        </div>
        <div class="activity" id="activity" data-mode="idle" aria-live="polite">
          <div class="activity-orb" aria-hidden="true"><span class="ring-a"></span><span class="ring-b"></span></div>
          <div class="activity-copy">
            <div class="activity-kicker"><span id="action-label">SESSION READY</span><span> / </span><span id="action-tool">awaiting a directive</span></div>
            <div class="activity-text" id="action-text">The workspace is local. Review edits before they land.</div>
          </div>
          <div class="activity-bars" aria-hidden="true"><span></span><span></span><span></span><span></span><span></span></div>
          <div class="activity-time"><span id="action-timer">00:00</span><small>elapsed</small></div>
        </div>
        <div id="approval" class="approval"><div class="approval-title" id="approval-reason">Approval required</div><pre id="approval-preview" class="approval-preview"></pre><div class="approval-actions"><button class="btn primary" id="approve-once">Allow once</button><button class="btn" id="approve-session">Allow session</button><button class="btn stop" id="approve-deny">Deny</button></div></div>
        <div class="feed" id="timeline">
          <div class="welcome" id="welcome">
            <div class="welcome-kicker">SYNTHCODE &nbsp; / &nbsp; LOCAL CODE INTELLIGENCE</div>
            <div class="core-metrics">
              <div><b id="metric-files">--</b><span>FILES</span></div>
              <div><b id="metric-voices">--</b><span>VOICES</span></div>
              <div><b id="metric-changes">00</b><span>CHANGES</span></div>
              <div><b id="metric-agents">00</b><span>AGENTS</span></div>
            </div>
            <div class="zero-core" aria-hidden="true">
              <span class="ring one"></span><span class="ring two"></span><span class="ring three"></span>
              <span class="core-diamond"></span>
            </div>
            <h1>What should we<br><em>make real?</em></h1>
            <p>A focused coding partner for exploring, editing, and reviewing your workspace. Describe the outcome; Synthcode will show its work as it goes.</p>
            <div class="suggestions">
              <button class="suggestion" data-prompt="Explore this repository and give me a concise map of its architecture, key modules, and how to run its tests."><span class="suggestion-icon">⌕</span><strong>Map the codebase</strong><small>Find the entry points and how the pieces connect.</small></button>
              <button class="suggestion" data-prompt="Inspect this workspace for a likely bug. Trace the relevant code and explain the smallest safe fix before changing anything."><span class="suggestion-icon">⌁</span><strong>Trace a defect</strong><small>Follow behavior to its root cause.</small></button>
              <button class="suggestion" data-prompt="Review the current workspace changes for correctness and edge cases. Report findings with file and line references."><span class="suggestion-icon">◫</span><strong>Review a patch</strong><small>Surface risks and overlooked edge cases.</small></button>
            </div>
            <div class="welcome-foot"><span>LOCAL WORKSPACE</span><span>REVIEWABLE EDITS</span><span>PERMISSION GATES</span></div>
          </div>
        </div>
        <div class="composer-wrap"><div class="composer"><textarea class="prompt" id="prompt" rows="2" placeholder="Message Synthcode…"></textarea><div class="composer-bottom"><button class="icon-btn" id="voice-toggle" title="Enable voice output" aria-label="Toggle mute">♫</button><span class="composer-hint">Enter to send · Shift + Enter for a new line</span><button class="btn primary" id="send">Run task&nbsp; ↗</button></div></div></div>
      </section>
      <aside class="inspector panel">
        <div class="panel"><div class="panel-head"><span class="panel-title">Changes</span><span class="count" id="diff-count">0 FILES</span></div><div id="diff-files"><div class="diff-empty">Changes will appear here<br>as the agent works.</div></div></div>
        <div class="panel"><div class="panel-head"><span class="panel-title">Subagents</span><span class="count" id="agent-count">0 ACTIVE</span></div><div id="subagents"><div class="diff-empty">No delegated work yet.</div></div></div>
        <div class="panel"><div class="panel-head"><span class="panel-title">Safety</span><span class="count">ENABLED</span></div><div class="voice-line">Workspace-scoped tools<br>Edits are reversible<br>Approvals required in Ask mode</div></div>
      </aside>
    </main>
    <footer class="statusbar"><span class="status-live"><span class="dot status-dot-inline" id="status-dot" data-state="connecting"></span><span id="status" data-state="connecting">Connecting…</span></span><span id="voice-status">Voice idle</span><span class="statusbar-tail">SYNTHCODE · LOCAL-FIRST AGENT</span></footer>
  </div>
  <script type="module" nonce="__SYNTHCODE_NONCE__">
    const TOKEN = "__SYNTHCODE_TOKEN__";
    const BEARER = "__SYNTHCODE_BEARER__";
    const authHeaders = () => {
      const h = { 'Content-Type': 'application/json', 'X-Synthcode-Token': TOKEN };
      if (BEARER) h['Authorization'] = `Bearer ${BEARER}`;
      return h;
    };
    const withToken = (url) => BEARER ? `${url}${url.includes('?') ? '&' : '?'}token=${encodeURIComponent(BEARER)}` : url;
    const $ = (id) => document.getElementById(id);
    const sendCmd = async (payload) => {
      const response = await fetch(withToken('/api/command'), {
        method: 'POST',
        headers: authHeaders(),
        body: JSON.stringify(payload)
      });
      const raw = await response.text();
      let parsed = null;
      try { parsed = raw ? JSON.parse(raw) : null; } catch (_) { /* non-JSON */ }
      if (!response.ok) {
        const msg = (parsed && typeof parsed.error === 'string' && parsed.error) || raw || `HTTP ${response.status}`;
        throw new Error(msg);
      }
      return parsed ?? {};
    };
    const showError = (error) => {
      const msg = error?.message || String(error);
      addMessage('error', msg, 'Connection');
      $('status').textContent = msg;
      setActivity('error', 'RUN ERROR', 'command/event', msg);
    };
    const timeline = $('timeline');
    const scrollFeed = () => {
      const nearBottom = (timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight) < 80;
      if (nearBottom) timeline.scrollTop = timeline.scrollHeight;
    };
    let welcome = $('welcome');
    let lastAssistant = null;
    let pendingCallId = null;
    let diffMap = new Map();
    let agentMap = new Map();
    let audioCtx = null;
    let muted = false;
    let turnStartedAt = 0;
    let activityClock = null;
    const formatElapsed = (milliseconds) => {
      const seconds = Math.floor(milliseconds / 1000);
      return `${String(Math.floor(seconds / 60)).padStart(2, '0')}:${String(seconds % 60).padStart(2, '0')}`;
    };
    const setActivity = (mode, label, detail, text) => {
      $('activity').dataset.mode = mode;
      $('activity').classList.toggle('busy', mode === 'busy');
      $('center').classList.toggle('busy', mode === 'busy');
      $('action-label').textContent = label;
      $('action-tool').textContent = detail;
      $('action-text').textContent = text;
    };
    const beginActivityClock = () => {
      clearInterval(activityClock);
      turnStartedAt = Date.now();
      $('action-timer').textContent = '00:00';
      activityClock = setInterval(() => {
        $('action-timer').textContent = formatElapsed(Date.now() - turnStartedAt);
      }, 1000);
    };
    const endActivityClock = (durationMs) => {
      clearInterval(activityClock);
      activityClock = null;
      $('action-timer').textContent = formatElapsed(durationMs ?? (Date.now() - turnStartedAt));
      turnStartedAt = 0;
    };
    const addMessage = (kind, text, label) => {
      welcome?.remove(); welcome = null;
      const row = document.createElement('article'); row.className = `message ${kind}`;
      const head = document.createElement('div'); head.className = 'message-head';
      const avatar = document.createElement('span'); avatar.className = 'avatar'; avatar.textContent = kind === 'user' ? 'Y' : kind === 'assistant' ? '✳' : kind === 'error' ? '!' : '↳';
      const who = document.createElement('span'); who.textContent = label || (kind === 'user' ? 'You' : kind === 'assistant' ? 'Synthcode' : 'Activity');
      head.append(avatar, who);
      const body = document.createElement('div'); body.className = 'message-body'; body.textContent = text;
      row.append(head, body); timeline.appendChild(row); scrollFeed(); return body;
    };
    const updateDiffs = () => {
      $('diff-count').textContent = `${diffMap.size} FILE${diffMap.size === 1 ? '' : 'S'}`;
      $('metric-changes').textContent = String(diffMap.size).padStart(2, '0');
      const holder = $('diff-files'); holder.replaceChildren();
      if (!diffMap.size) {
        const empty = document.createElement('div'); empty.className = 'diff-empty'; empty.textContent = 'Changes will appear here as the agent works.'; holder.append(empty); return;
      }
      for (const [path, patch] of diffMap) {
        const row = document.createElement('div'); row.className = 'diff-file-row';
        const name = document.createElement('div'); name.className = 'diff-file'; name.textContent = '▸ ' + path;
        const toggle = document.createElement('button'); toggle.className = 'btn diff-toggle'; toggle.type = 'button'; toggle.textContent = 'Expand';
        row.append(name, toggle);
        holder.append(row);
        const code = document.createElement('pre'); code.className = 'diff-code';
        code.style.maxHeight = '140px';
        const lines = patch.split('\n');
        const previewLines = lines.slice(0, 120);
        for (const line of previewLines) {
          const span = document.createElement('span'); span.textContent = line + '\n';
          if (line.startsWith('+') && !line.startsWith('+++')) span.className = 'add';
          else if (line.startsWith('-') && !line.startsWith('---')) span.className = 'del';
          else if (line.startsWith('@@')) span.className = 'hunk';
          code.append(span);
        }
        if (lines.length > previewLines.length) {
          const more = document.createElement('span'); more.className = 'hunk'; more.textContent = `… ${lines.length - previewLines.length} more lines (expand to view)\n`; code.append(more);
        }
        let expanded = false;
        toggle.onclick = () => {
          expanded = !expanded;
          toggle.textContent = expanded ? 'Collapse' : 'Expand';
          code.style.maxHeight = expanded ? '60vh' : '140px';
          if (expanded && code.dataset.full !== '1') {
            code.replaceChildren();
            for (const line of lines) {
              const span = document.createElement('span'); span.textContent = line + '\n';
              if (line.startsWith('+') && !line.startsWith('+++')) span.className = 'add';
              else if (line.startsWith('-') && !line.startsWith('---')) span.className = 'del';
              else if (line.startsWith('@@')) span.className = 'hunk';
              code.append(span);
            }
            code.dataset.full = '1';
          }
        };
        holder.append(code);
      }
    };
    const updateAgents = () => {
      $('agent-count').textContent = `${agentMap.size} ACTIVE`;
      $('metric-agents').textContent = String(agentMap.size).padStart(2, '0');
      const holder = $('subagents'); holder.replaceChildren();
      if (!agentMap.size) { const empty = document.createElement('div'); empty.className = 'diff-empty'; empty.textContent = 'No delegated work yet.'; holder.append(empty); return; }
      for (const agent of agentMap.values()) {
        const row = document.createElement('div'); row.className = 'agent-row';
        const top = document.createElement('div'); top.className = 'agent-top';
        const role = document.createElement('span'); role.textContent = agent.role;
        const status = document.createElement('span'); status.className = 'agent-status'; status.textContent = agent.status;
        const detail = document.createElement('div'); detail.className = 'agent-detail'; detail.textContent = agent.summary;
        top.append(role, status);
        row.append(top, detail);
        if (!['stopped', 'completed', 'failed'].includes(String(agent.status).toLowerCase())) {
          const actions = document.createElement('div'); actions.style.marginTop = '6px';
          const stopBtn = document.createElement('button'); stopBtn.className = 'btn stop'; stopBtn.textContent = 'Stop';
          stopBtn.onclick = () => sendCmd({ type: 'stop_subagent', subagent_id: agent.subagent_id }).catch(showError);
          actions.append(stopBtn);
          row.append(actions);
        }
        holder.append(row);
      }
    };
    const applyHealth = (health) => {
      if (health.provider) $('provider').value = health.provider;
      if (health.mode) $('mode').value = health.mode;
      $('session-sub').textContent = `${health.provider || 'provider'} · ${health.model || 'model'}`;
      $('model-pill').textContent = health.model || 'MODEL READY';
      $('voice-pill').textContent = health.default_voice || $('voice-pill').textContent;
      const modeOpt = $('mode').selectedOptions[0];
      $('mode-pill').textContent = modeOpt ? modeOpt.text.toUpperCase() : String(health.mode || 'ask').toUpperCase();
    };
    const syncHealth = async () => {
      const r = await fetch(withToken('/api/health'));
      if (!r.ok) throw new Error(`Unable to refresh health (HTTP ${r.status})`);
      const health = await r.json();
      applyHealth(health);
      return health;
    };
    let health = { provider: $('provider').value, mode: $('mode').value, model: '', default_voice: 'Zoey' };
    try { health = await syncHealth(); } catch (error) { showError(error); }
    $('workspace-name').textContent = `WORKSPACE / ${location.hostname === '127.0.0.1' ? 'LOCAL SESSION' : location.hostname}`;
    $('project-path').textContent = 'LOCAL WORKSPACE';
    const submitProvider = async () => {
      const previous = health.provider;
      const key = $('provider-key').value.trim();
      try {
        await sendCmd({ type: 'set_provider', provider_id: $('provider').value, model: null, api_key: key ? key : null });
        await syncHealth();
      } catch (error) {
        try { await syncHealth(); } catch (_) { $('provider').value = previous; }
        showError(error);
      }
    };
    $('provider').onchange = submitProvider;
    $('provider-key').addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault(); submitProvider(); }
    });
    $('mode').onchange = async (e) => {
      const previous = health.mode || 'ask';
      try {
        await sendCmd({ type: 'set_mode', mode: e.target.value });
        await syncHealth();
      } catch (error) {
        try { await syncHealth(); } catch (_) { $('mode').value = previous; $('mode-pill').textContent = ($('mode').selectedOptions[0]?.text || previous).toUpperCase(); }
        showError(error);
      }
    };
    $('undo-btn').onclick = () => sendCmd({ type: 'undo', scope: 'last-edit' }).catch(showError);
    $('stop-speech-btn').onclick = () => sendCmd({ type: 'stop_speech' }).catch(showError);
    $('stop-btn').onclick = () => {
      $('status').textContent = 'Stopping…';
      Promise.allSettled([sendCmd({ type: 'cancel_turn' }), sendCmd({ type: 'stop_speech' })]).then((results) => {
        const failed = results.find(r => r.status === 'rejected');
        if (failed) showError(failed.reason);
      });
    };

    let files = [];
    try {
      const r = await fetch(withToken('/api/files'));
      if (!r.ok) throw new Error(`Unable to load files (HTTP ${r.status})`);
      files = await r.json();
    } catch (error) { showError(error); files = []; }
    $('metric-files').textContent = files.length > 999 ? '999+' : String(files.length);
    $('project-path').textContent = `LOCAL · ${files.length} FILES`;
    const renderFiles = (query = '') => {
      const list = $('files'); list.replaceChildren();
      for (const file of files.filter(f => f.toLowerCase().includes(query.toLowerCase())).slice(0, 100)) {
        const li = document.createElement('li'); const icon = document.createElement('span'); icon.className = 'file-icon'; icon.textContent = file.includes('.') ? '◇' : '▸';
        const label = document.createElement('span'); label.className = 'file-name'; label.textContent = file; li.append(icon, label);
        li.onclick = () => { $('prompt').value += ` @${file}`; $('prompt').focus(); }; list.append(li);
      }
    };
    renderFiles();
    $('file-search').oninput = (e) => renderFiles(e.target.value);
    let selectedVoiceId = (health && health.default_voice) || 'Zoey';
    let voices = [];
    try {
      const r = await fetch(withToken('/api/voices'));
      if (!r.ok) throw new Error(`Unable to load voices (HTTP ${r.status})`);
      voices = await r.json();
    } catch (error) { showError(error); voices = []; }
    $('metric-voices').textContent = voices.length > 99 ? '99+' : String(voices.length);
    for (const voice of voices) {
      const li = document.createElement('li'); li.textContent = `${voice.id} · ${voice.group}`;
      li.onclick = async () => {
        try {
          await sendCmd({ type: 'select_voice', voice_id: voice.id });
          selectedVoiceId = voice.id;
          $('voice-pill').textContent = voice.id;
        } catch (error) { showError(error); }
      };
      $('voices').append(li);
    }
    $('download-voice-btn').onclick = () => sendCmd({ type: 'download_voice', voice_id: selectedVoiceId }).catch(showError);
    $('speak-btn').onclick = () => {
      const text = $('speak-text').value.trim();
      if (!text) return;
      sendCmd({ type: 'speak_text', text }).catch(showError);
    };
    $('start-listen-btn').onclick = () => sendCmd({ type: 'start_listening' }).catch(showError);
    $('stop-listen-btn').onclick = () => sendCmd({ type: 'stop_listening' }).catch(showError);
    $('new-session-btn').onclick = () => sendCmd({ type: 'new_session' }).catch(showError);
    $('load-session-btn').onclick = () => {
      const sessionId = $('session-id').value.trim();
      if (!sessionId) return;
      sendCmd({ type: 'load_session', session_id: sessionId }).catch(showError);
    };
    $('project-title').textContent = location.pathname === '/' ? 'Workspace' : decodeURIComponent(location.pathname.slice(1));
    const approvalBox = $('approval');
    const decide = (decision) => {
      if (!pendingCallId) return;
      sendCmd({ type: 'approve_tool_call', call_id: pendingCallId, decision }).then(() => { pendingCallId = null; approvalBox.classList.remove('show'); }).catch(showError);
    };
    $('approve-once').onclick = () => decide({ kind: 'allow_once' });
    $('approve-session').onclick = () => decide({ kind: 'allow_session' });
    $('approve-deny').onclick = () => decide({ kind: 'deny', reason: 'Denied in WebUI' });
    let es = null;
    const setConnection = (state, label) => {
      const btn = $('reconnect-btn');
      if (btn) btn.textContent = label;
      for (const id of ['connection-dot','status-dot']) { const d=$(id); if (d) d.dataset.state = state; }
      if (label === 'Connected' && $('status').textContent === 'Connecting…') $('status').textContent = 'Ready';
      if (state === 'disconnected' || state === 'reconnecting') $('status').textContent = label === 'Disconnected' ? 'Disconnected — click connection to retry' : 'Reconnecting…';
    };
    const connectEvents = () => {
      if (es) { try { es.close(); } catch (_) {} }
      setConnection('connecting', 'Connecting…');
      es = new EventSource(withToken('/api/events'));
      es.onopen = () => {
        const wasDisconnected = ['Connecting…','Reconnecting…','Disconnected — click connection to retry','Disconnected — retrying…'].includes($('status').textContent);
        setConnection('online', 'Connected');
        if (wasDisconnected) $('status').textContent = 'Ready';
        syncHealth().catch(() => {});
      };
      es.onerror = () => {
        const closed = !es || es.readyState === EventSource.CLOSED;
        setConnection(closed ? 'disconnected' : 'reconnecting', closed ? 'Disconnected' : 'Reconnecting…');
        if (closed) {
          $('status').textContent = 'Disconnected — retrying…';
          setTimeout(connectEvents, 1500);
        }
      };
        es.onmessage = onSseMessage;
    };
    const onSseMessage = (ev) => {
      try {
        const msg = JSON.parse(ev.data);
        if (msg.type === 'token_delta') {
          if (!lastAssistant) lastAssistant = addMessage('assistant', '', 'Synthcode');
          lastAssistant.parentElement.classList.add('streaming');
          lastAssistant.textContent += msg.text; scrollFeed();
        } else if (msg.type === 'turn_started') {
          lastAssistant = null; $('status').textContent = 'Working…';
          $('session-sub').textContent = `Turn ${msg.turn_id} · In progress`;
          beginActivityClock();
          setActivity('busy', 'RUNNING', 'agent turn', 'Following the task through the workspace.');
        } else if (msg.type === 'diff_updated') {
          diffMap.set(msg.path, msg.unified_diff); updateDiffs(); $('status').textContent = 'Changes ready for review';
          if (turnStartedAt) setActivity('busy', 'EDITING', msg.path, 'A workspace change is ready to inspect.');
        } else if (msg.type === 'tool_requested') {
          addMessage('tool', `${msg.tool}  ·  ${msg.summary}`, 'Tool call');
          if (turnStartedAt) setActivity('busy', 'TOOL ACTIVE', msg.tool, msg.summary);
        } else if (msg.type === 'tool_completed') {
          addMessage('event', `${msg.ok ? '✓' : '×'}  ${msg.output_summary}`, 'Tool result');
          if (turnStartedAt) setActivity('busy', 'TOOL RESULT', msg.ok ? 'complete' : 'failed', msg.output_summary);
        } else if (msg.type === 'approval_required') {
          pendingCallId = msg.call_id;
          $('approval-reason').textContent = `Approval required · ${msg.reason}`;
          $('approval-preview').textContent = msg.preview;
          approvalBox.classList.add('show');
          $('status').textContent = 'Waiting for approval';
          setActivity('approval', 'APPROVAL REQUIRED', 'permission gate', msg.reason);
        } else if (msg.type === 'subagent_event') {
          agentMap.set(msg.subagent_id, msg); updateAgents();
        } else if (msg.type === 'voice_state') {
          if (msg.voice_id) { $('voice-pill').textContent = msg.voice_id; selectedVoiceId = msg.voice_id; }
          const progress = (typeof msg.progress === 'number' && isFinite(msg.progress)) ? msg.progress : null;
          if (progress !== null && msg.status === 'downloading') {
            const pct = Math.max(0, Math.min(100, Math.round(progress * 100)));
            $('voice-status').textContent = `Voice ${msg.status} · ${pct}%`;
          } else {
            $('voice-status').textContent = `Voice ${msg.status}`;
          }
          if (msg.status === 'speaking' || msg.status === 'synthesizing') {
            voiceEnabled = true;
          }
          syncVoiceUi();
        } else if (msg.type === 'stt_state') {
          // partial_text is provisional only; final_text is authoritative.
          if (msg.partial_text && !msg.final_text) {
            $('voice-status').textContent = `Microphone ${msg.status} · partial: ${msg.partial_text}`;
            $('status').textContent = `Mic ${msg.status}: ${msg.partial_text}`;
          } else {
            $('voice-status').textContent = `Microphone ${msg.status}`;
          }
          if (msg.final_text) {
            const current = $('prompt').value;
            if (!(current.endsWith(msg.final_text) || current.includes(msg.final_text))) {
              $('prompt').value += (current ? ' ' : '') + msg.final_text;
            } else if (!current) {
              $('prompt').value = msg.final_text;
            }
          }
        } else if (msg.type === 'session_loaded') {
          timeline.replaceChildren();
          diffMap.clear(); agentMap.clear();
          welcome = null; lastAssistant = null; pendingCallId = null;
          approvalBox.classList.remove('show');
          updateDiffs(); updateAgents();
          const entries = Array.isArray(msg.entries) ? msg.entries : [];
          for (const e of entries) {
            const text = (e && typeof e.text === 'string') ? e.text.trim() : '';
            if (!text) continue;
            const kind = e.kind || 'system';
            if (kind === 'user') addMessage('user', text, 'You');
            else if (kind === 'assistant') addMessage('assistant', text, 'Synthcode');
            else if (kind === 'tool_call') addMessage('tool', text, 'Tool call');
            else if (kind === 'tool_result') addMessage('event', text, 'Tool result');
            else addMessage('event', `[${kind}] ${text}`, 'Session');
          }
          if (msg.session_id) {
            $('session-id').value = msg.session_id;
            $('session-sub').textContent = `Loaded session ${msg.session_id}`;
            $('status').textContent = `Loaded session ${msg.session_id}`;
          }
          setActivity('idle', 'SESSION READY', 'session loaded', msg.session_id ? `Loaded ${msg.session_id}` : 'Session loaded');
        } else if (msg.type === 'mode_changed') {
          if (msg.mode) {
            $('mode').value = msg.mode;
            const modeOpt = $('mode').selectedOptions[0];
            $('mode-pill').textContent = modeOpt ? modeOpt.text.toUpperCase() : String(msg.mode).toUpperCase();
            $('status').textContent = `Mode: ${$('mode-pill').textContent}`;
          }
        } else if (msg.type === 'provider_changed') {
          if (msg.provider_id) $('provider').value = msg.provider_id;
          const keyInd = $('provider-key-indicator');
          if (keyInd) keyInd.style.display = msg.has_api_key === true ? 'inline' : 'none';
          const keyNote = msg.has_api_key === true ? ' · key' : '';
          if (msg.model) {
            $('model-pill').textContent = msg.model;
            $('session-sub').textContent = `${msg.provider_id || $('provider').value || 'provider'} · ${msg.model}${keyNote}`;
          }
          $('status').textContent = `Provider: ${msg.provider_id || ''}${msg.model ? '/' + msg.model : ''}${keyNote}`;
        } else if (msg.type === 'turn_finished') {
          $('status').textContent = `${msg.stats.tool_calls} tool calls · ${msg.stats.duration_ms} ms`;
          $('session-sub').textContent = msg.summary || 'Session ready';
          if (lastAssistant) lastAssistant.parentElement.classList.remove('streaming');
          endActivityClock(msg.stats.duration_ms);
          setActivity('idle', 'SESSION READY', 'turn complete', msg.summary || 'Review the response and any workspace changes.');
          lastAssistant = null;
        } else if (msg.type === 'error') {
          const code = String(msg.code || '');
          const recoverable = !!msg.recoverable;
          const isVoice = code.startsWith('voice_') || code.startsWith('tts_');
          const isStt = code.startsWith('stt_');
          const voiceSttRecoverable = recoverable && (isVoice || isStt);
          addMessage('error', msg.message, 'Harness error');
          if (voiceSttRecoverable) {
            const label = isStt ? 'STT ERROR' : 'VOICE ERROR';
            $('status').textContent = `${label}: ${msg.message}`;
            setActivity('error', label, code || 'voice/stt', msg.message);
            if (isVoice) $('voice-status').textContent = `Voice error · ${msg.message}`;
            if (isStt) $('voice-status').textContent = `Microphone error · ${msg.message}`;
          } else {
            $('status').textContent = 'An error occurred';
            clearInterval(activityClock); activityClock = null;
            setActivity('error', 'RUN ERROR', 'harness event', msg.message);
            syncHealth().catch(() => {});
          }
        }
      } catch (error) { showError(error); }
    };
    $('reconnect-btn').onclick = () => connectEvents();
    connectEvents();
    let audioStreamActive = false;
    let audioAbort = null;
    let audioCarry = new Uint8Array(0);
    let audioNextStart = 0;
    const playPcmBytes = (bytes) => {
      if (!audioCtx || bytes.byteLength < 2) return;
      const merged = new Uint8Array(audioCarry.length + bytes.byteLength);
      merged.set(audioCarry, 0);
      merged.set(bytes, audioCarry.length);
      const even = merged.byteLength - (merged.byteLength % 2);
      audioCarry = merged.slice(even);
      if (even < 2 || muted) return;
      const pcm = new Int16Array(merged.buffer, merged.byteOffset, even / 2);
      const audio = audioCtx.createBuffer(1, pcm.length, 24000);
      const samples = audio.getChannelData(0);
      for (let i = 0; i < pcm.length; i++) samples[i] = pcm[i] / 32768;
      const source = audioCtx.createBufferSource();
      source.buffer = audio;
      source.connect(audioCtx.destination);
      const startAt = Math.max(audioCtx.currentTime, audioNextStart);
      source.start(startAt);
      audioNextStart = startAt + audio.duration;
    };
    const stopAudioStream = () => {
      audioStreamActive = false;
      if (audioAbort) { try { audioAbort.abort(); } catch (_) {} audioAbort = null; }
    };
    const startAudioStream = async () => {
      if (audioAbort) return; // already in flight
      audioStreamActive = true;
      while (audioStreamActive) {
        try {
          audioAbort = new AbortController();
          const response = await fetch(withToken('/api/audio/stream'), { signal: audioAbort.signal });
          if (!response.ok || !response.body) throw new Error(`Audio stream failed (${response.status})`);
          const reader = response.body.getReader();
          while (audioStreamActive) {
            const { value, done } = await reader.read();
            if (done) break;
            if (value && value.byteLength) playPcmBytes(value);
          }
        } catch (error) {
          if (!audioStreamActive) break;
          if (error && error.name === 'AbortError') break;
          $('status').textContent = 'Audio stream reconnecting…';
          await new Promise(resolve => setTimeout(resolve, 500));
        } finally {
          // loop will recreate abort controller if still active
        }
      }
      audioAbort = null;
    };
    $('audio-btn').onclick = async () => {
      try {
        audioCtx ||= new (window.AudioContext || window.webkitAudioContext)({ sampleRate: 24000 });
        await audioCtx.resume();
        voiceEnabled = true;
        syncVoiceUi();
        try { await sendCmd({ type: 'set_voice', enabled: true, voice_id: selectedVoiceId, muted, rate: null }); }
        catch (error) { showError(error); }
        if (!audioStreamActive) startAudioStream();
      } catch (error) { showError(error); }
    };
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) {
        if (audioStreamActive) stopAudioStream();
      } else if (voiceEnabled && !audioStreamActive) {
        startAudioStream();
      }
    });
    let voiceEnabled = false;
    const syncVoiceUi = () => {
      $('mute-btn').textContent = muted ? 'Unmute' : 'Mute';
      $('audio-btn').textContent = voiceEnabled ? 'Audio enabled' : 'Enable audio';
    };
    $('mute-btn').onclick = async () => {
      const prev = muted;
      muted = !muted;
      syncVoiceUi();
      try {
        await sendCmd({ type: 'set_voice', enabled: voiceEnabled, voice_id: selectedVoiceId, muted, rate: null });
      } catch (error) {
        muted = prev;
        syncVoiceUi();
        showError(error);
      }
    };
    $('voice-toggle').onclick = () => $('mute-btn').click();
    const submit = async () => {
      const input = $('prompt'); const text = input.value.trim();
      if (!text) return;
      addMessage('user', text, 'You'); input.value = ''; lastAssistant = null;
      $('status').textContent = 'Sending task…';
      try { await sendCmd({ type: 'submit_prompt', text, attachments: [], mode: null }); }
      catch (error) { showError(error); $('status').textContent = 'Unable to send'; }
    };
    $('send').onclick = submit;
    $('prompt').onkeydown = (e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); submit(); } };
    document.querySelectorAll('.suggestion').forEach(button => button.onclick = () => { $('prompt').value = button.dataset.prompt; $('prompt').focus(); });
  </script>
</body>
</html>
"##;

#[derive(Debug, Clone, Serialize)]
pub struct HealthPayload {
    pub status: &'static str,
    pub provider: String,
    pub model: String,
    pub mode: String,
    pub default_voice: String,
    pub stt_model: String,
    pub voice_count: usize,
}

#[derive(Default)]
struct HubInner {
    next_seq: u64,
    events: VecDeque<(u64, HarnessEvent)>,
    diffs: std::collections::BTreeMap<String, String>,
    audio_pcm: VecDeque<i16>,
}

/// Shared broadcast event ring buffer & PCM audio hub feeding persistent `/api/events` (SSE),
/// `/api/diff?path=...`, and `/api/audio/stream`. Multiple SSE clients each receive every event
/// independently using their own cursor.
#[derive(Clone, Default)]
pub struct EventHub {
    inner: Arc<(Mutex<HubInner>, Condvar)>,
}

impl EventHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_seq(&self) -> u64 {
        let (lock, _) = &*self.inner;
        lock.lock().expect("event hub poisoned").next_seq
    }

    pub fn push_event(&self, event: HarnessEvent) {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().expect("event hub poisoned");
        if let HarnessEvent::AudioChunk { pcm_i16, .. } = &event {
            guard.audio_pcm.extend(pcm_i16.iter().copied());
            while guard.audio_pcm.len() > 24_000 * 5 {
                guard.audio_pcm.pop_front();
            }
            cvar.notify_all();
            // Do not duplicate large raw PCM arrays into the JSON SSE stream.
            return;
        }
        if let HarnessEvent::DiffUpdated { path, unified_diff } = &event {
            guard.diffs.insert(path.clone(), unified_diff.clone());
        }
        let seq = guard.next_seq;
        guard.next_seq += 1;
        guard.events.push_back((seq, event));
        while guard.events.len() > 512 {
            guard.events.pop_front();
        }
        cvar.notify_all();
    }

    pub fn get_diff(&self, path: &str) -> Option<String> {
        let (lock, _) = &*self.inner;
        lock.lock()
            .expect("event hub poisoned")
            .diffs
            .get(path)
            .cloned()
    }

    /// Reads all events with sequence >= `cursor` without destroying them for other clients.
    pub fn read_sse_from(&self, cursor: &mut u64) -> String {
        let (lock, _) = &*self.inner;
        let guard = lock.lock().expect("event hub poisoned");
        let mut out = String::new();
        for (seq, ev) in &guard.events {
            if *seq >= *cursor {
                out.push_str(&format_sse_event_with_id(*seq, ev));
                *cursor = seq + 1;
            }
        }
        out
    }

    pub fn drain_sse(&self) -> String {
        let mut cursor = 0u64;
        self.read_sse_from(&mut cursor)
    }

    pub fn wait_sse_from(&self, cursor: &mut u64, timeout: Duration) -> String {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().expect("event hub poisoned");
        if guard.events.back().is_none_or(|(seq, _)| *seq < *cursor) {
            let (g, _) = cvar
                .wait_timeout(guard, timeout)
                .expect("event hub poisoned");
            guard = g;
        }
        let mut out = String::new();
        for (seq, ev) in &guard.events {
            if *seq >= *cursor {
                out.push_str(&format_sse_event_with_id(*seq, ev));
                *cursor = seq + 1;
            }
        }
        out
    }

    pub fn drain_pcm_le_bytes(&self) -> Vec<u8> {
        let (lock, _) = &*self.inner;
        let mut guard = lock.lock().expect("event hub poisoned");
        let mut bytes = Vec::with_capacity(guard.audio_pcm.len() * 2);
        while let Some(sample) = guard.audio_pcm.pop_front() {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    pub fn wait_pcm_le_bytes(&self, timeout: Duration) -> Vec<u8> {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().expect("event hub poisoned");
        if guard.audio_pcm.is_empty() {
            let (g, _) = cvar
                .wait_timeout(guard, timeout)
                .expect("event hub poisoned");
            guard = g;
        }
        let mut bytes = Vec::with_capacity(guard.audio_pcm.len() * 2);
        while let Some(sample) = guard.audio_pcm.pop_front() {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    pub fn flush_audio(&self) {
        let (lock, _) = &*self.inner;
        lock.lock().expect("event hub poisoned").audio_pcm.clear();
    }
}


pub fn health_payload(cfg: &Config) -> HealthPayload {
    let resolved = cfg.resolve_provider(None, None).ok();
    let mode = match cfg.permission_mode {
        synthcode_config::PermissionMode::ReadOnly => "read-only",
        synthcode_config::PermissionMode::Ask => "ask",
        synthcode_config::PermissionMode::AutoEdit => "auto-edit",
        synthcode_config::PermissionMode::Trusted => "trusted",
    };
    HealthPayload {
        status: "ok",
        provider: resolved
            .as_ref()
            .map(|r| r.id.clone())
            .unwrap_or_else(|| cfg.provider.default.clone()),
        model: resolved.map(|r| r.model).unwrap_or_default(),
        mode: mode.to_string(),
        default_voice: cfg.voice.default_voice.clone(),
        stt_model: cfg.voice.stt_model.clone(),
        voice_count: catalog::builtin_voices().len(),
    }
}

pub fn format_sse_event(event: &HarnessEvent) -> String {
    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    format!("data: {payload}\n\n")
}

pub fn format_sse_event_with_id(seq: u64, event: &HarnessEvent) -> String {
    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    format!("id: {seq}\ndata: {payload}\n\n")
}

fn generate_session_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hash, Hasher};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let rs = RandomState::new();
    let mut h = rs.build_hasher();
    nanos.hash(&mut h);
    pid.hash(&mut h);
    let r = h.finish();
    format!("sc-{nanos:x}-{r:016x}")
}

fn generate_nonce() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hash, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let rs = RandomState::new();
    let mut h = rs.build_hasher();
    nanos.hash(&mut h);
    c.hash(&mut h);
    pid.hash(&mut h);
    let r = h.finish();
    format!("scn-{nanos:x}-{c:x}-{r:016x}")
}

fn host_name(host: &str) -> &str {
    let h = host.trim();
    if h == "::1" {
        return h;
    }
    if h.starts_with('[') {
        if let Some(end) = h.find(']') {
            return &h[..=end];
        }
        return h;
    }
    match h.rsplit_once(':') {
        Some((name, port)) if !name.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => name,
        _ => h,
    }
}

fn is_allowed_host(host: Option<&str>, bind_addr: &str, allow_remote_auth: bool) -> bool {
    let Some(host) = host else {
        return false;
    };
    let name = host_name(host);
    let is_loopback = matches!(name, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    if is_loopback {
        return true;
    }
    if allow_remote_auth {
        let bind_host = host_name(bind_addr);
        if !bind_host.is_empty()
            && !matches!(bind_host, "0.0.0.0" | "[::]" | "::")
            && name.eq_ignore_ascii_case(bind_host)
        {
            return true;
        }
    }
    false
}

fn is_loopback_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    };
    matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

fn list_workspace_files() -> Vec<String> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    fn walk(root: &std::path::Path, dir: &std::path::Path, depth: usize, out: &mut Vec<String>) {
        if depth > 3 || out.len() >= 150 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if matches!(name.as_str(), ".git" | "target" | "node_modules") {
                continue;
            }
            if p.is_dir() {
                walk(root, &p, depth + 1, out);
            } else if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().to_string());
            }
        }
    }
    walk(&cwd, &cwd, 0, &mut out);
    out.sort();
    out
}

fn render_index_html(token: &str, bearer_for_html: &str, nonce: &str) -> String {
    INDEX_HTML
        .replace("__SYNTHCODE_TOKEN__", token)
        .replace("__SYNTHCODE_BEARER__", bearer_for_html)
        .replace("__SYNTHCODE_NONCE__", nonce)
}

fn csp_header_value(nonce: &str) -> String {
    format!(
        "default-src 'self'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; connect-src 'self'; img-src 'self' data:; media-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
    )
}

/// Runs the embedded WebUI HTTP server bound strictly to `127.0.0.1` by default.
/// Flips `cancel_flag` immediately on `CancelTurn` without waiting for the worker thread.
/// When `bearer_token` is `Some`, every API endpoint requires `Authorization: Bearer <token>`
/// (or `?token=<token>` for `EventSource` / audio).
pub fn serve_blocking(
    bind_addr: &str,
    cfg: Config,
    hub: EventHub,
    on_command: Arc<Mutex<Vec<HarnessCommand>>>,
    cancel_flag: Arc<std::sync::atomic::AtomicBool>,
    bearer_token: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let server = tiny_http::Server::http(bind_addr).map_err(|e| e.to_string())?;
    serve_on(
        server,
        bind_addr,
        cfg,
        hub,
        on_command,
        cancel_flag,
        bearer_token,
    )
}

fn write_chunked_frame<W: std::io::Write>(mut w: W, data: &[u8]) -> std::io::Result<()> {
    write!(w, "{:x}\r\n", data.len())?;
    w.write_all(data)?;
    w.write_all(b"\r\n")?;
    w.flush()
}

fn write_http_chunked_headers<W: std::io::Write>(
    mut w: W,
    content_type: &str,
) -> std::io::Result<()> {
    write!(
        w,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )?;
    w.flush()
}

fn serve_on(
    server: tiny_http::Server,
    bind_addr: &str,
    cfg: Config,
    hub: EventHub,
    on_command: Arc<Mutex<Vec<HarnessCommand>>>,
    cancel_flag: Arc<std::sync::atomic::AtomicBool>,
    bearer_token: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let token = generate_session_token();
    let bearer_for_html = bearer_token.clone().unwrap_or_default();
    let health_json = serde_json::to_string(&health_payload(&cfg))?;
    let voices_dir = synthcode_voice::cache::VoicePaths::default_locations().voices_dir;
    let voices_json = serde_json::to_string(&catalog::list_catalog(&voices_dir))?;

    for mut req in server.incoming_requests() {
        let raw_url = req.url().to_string();
        let (url_owned, query_owned) = match raw_url.split_once('?') {
            Some((u, q)) => (u.to_string(), q.to_string()),
            None => (raw_url.clone(), String::new()),
        };
        let url = url_owned.as_str();
        let query = query_owned.as_str();
        let method = req.method().as_str().to_string();

        let host = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Host"))
            .map(|h| h.value.as_str());
        if !is_allowed_host(host, bind_addr, bearer_token.is_some()) {
            let _ = req.respond(
                tiny_http::Response::from_string(r#"{"ok":false,"error":"host not allowed"}"#)
                    .with_status_code(403),
            );
            continue;
        }

        // Enforce bearer token on all API routes and the index when remote auth is enabled.
        if let Some(expected) = &bearer_token
            && (url.starts_with("/api/") || url == "/" || url == "/index.html")
        {
            let header_ok = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .is_some_and(|h| {
                    h.value
                        .as_str()
                        .strip_prefix("Bearer ")
                        .is_some_and(|t| t == expected)
                });
            let query_ok = query
                .split('&')
                .any(|kv| kv.strip_prefix("token=").is_some_and(|t| t == expected));
            if !header_ok && !query_ok {
                let _ = req.respond(
                    tiny_http::Response::from_string(r#"{"ok":false,"error":"unauthorized"}"#)
                        .with_status_code(401),
                );
                continue;
            }
        }

        match (method.as_str(), url) {
            ("GET", "/") | ("GET", "/index.html") => {
                let nonce = generate_nonce();
                let html = render_index_html(&token, &bearer_for_html, &nonce);
                let csp = csp_header_value(&nonce);
                let resp = tiny_http::Response::from_string(html)
                    .with_header(
                        tiny_http::Header::from_bytes(
                            &b"Content-Type"[..],
                            &b"text/html; charset=utf-8"[..],
                        )
                        .unwrap(),
                    )
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Content-Security-Policy"[..], csp.as_bytes())
                            .unwrap(),
                    );
                let _ = req.respond(resp);
            }
            ("GET", "/favicon.svg") => {
                let resp = tiny_http::Response::from_string(
                        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path fill="#55e7ff" d="M32 2 60 18v28L32 62 4 46V18z"/><path fill="#03070c" d="m32 18 14 14-14 14-14-14z"/></svg>"##,
                    )
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"image/svg+xml"[..])
                            .unwrap(),
                    );
                let _ = req.respond(resp);
            }
            ("GET", "/api/health") => {
                let resp = tiny_http::Response::from_string(health_json.clone()).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap(),
                );
                let _ = req.respond(resp);
            }
            ("GET", "/api/files") => {
                let files_json =
                    serde_json::to_string(&list_workspace_files()).unwrap_or_else(|_| "[]".into());
                let resp = tiny_http::Response::from_string(files_json).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap(),
                );
                let _ = req.respond(resp);
            }
            ("GET", "/api/diff") => {
                let path = query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("path="))
                    .unwrap_or("");
                match hub.get_diff(path) {
                    Some(d) => {
                        let resp = tiny_http::Response::from_string(d).with_header(
                            tiny_http::Header::from_bytes(
                                &b"Content-Type"[..],
                                &b"text/plain; charset=utf-8"[..],
                            )
                            .unwrap(),
                        );
                        let _ = req.respond(resp);
                    }
                    None => {
                        let _ = req.respond(
                            tiny_http::Response::from_string("diff not found")
                                .with_status_code(404),
                        );
                    }
                }
            }
            ("GET", "/api/events") => {
                let start_cursor = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Last-Event-ID"))
                    .and_then(|h| h.value.as_str().parse::<u64>().ok())
                    .map(|id| id.saturating_add(1))
                    .unwrap_or(0);
                let hub2 = hub.clone();
                let _ = std::thread::Builder::new()
                    .name("synthcode-sse-client".to_string())
                    .spawn(move || {
                        let mut writer = req.into_writer();
                        if write_http_chunked_headers(&mut *writer, "text/event-stream").is_err() {
                            return;
                        }
                        let mut cursor = start_cursor;
                        loop {
                            let chunk = hub2.wait_sse_from(&mut cursor, Duration::from_secs(15));
                            let payload = if chunk.is_empty() {
                                b": keep-alive\n\n".to_vec()
                            } else {
                                chunk.into_bytes()
                            };
                            if write_chunked_frame(&mut *writer, &payload).is_err() {
                                break;
                            }
                        }
                        let _ = writer.write_all(b"0\r\n\r\n");
                        let _ = writer.flush();
                    });
            }
            ("GET", "/api/audio/stream") => {
                let hub2 = hub.clone();
                let _ = std::thread::Builder::new()
                    .name("synthcode-audio-client".to_string())
                    .spawn(move || {
                        let mut writer = req.into_writer();
                        if write_http_chunked_headers(
                            &mut *writer,
                            "audio/L16; rate=24000; channels=1",
                        )
                        .is_err()
                        {
                            return;
                        }
                        loop {
                            let chunk = hub2.wait_pcm_le_bytes(Duration::from_secs(15));
                            if chunk.is_empty() {
                                // No audio yet; keep waiting without busy-loop.
                                continue;
                            }
                            if write_chunked_frame(&mut *writer, &chunk).is_err() {
                                break;
                            }
                        }
                        let _ = writer.write_all(b"0\r\n\r\n");
                        let _ = writer.flush();
                    });
            }
            ("GET", "/api/voices") => {
                let resp = tiny_http::Response::from_string(voices_json.clone()).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap(),
                );
                let _ = req.respond(resp);
            }
            ("POST", "/api/command") => {
                let origin_ok = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Origin"))
                    .is_none_or(|h| is_loopback_origin(h.value.as_str()));
                if !origin_ok {
                    let _ = req.respond(
                        tiny_http::Response::from_string(
                            r#"{"ok":false,"error":"origin rejected"}"#,
                        )
                        .with_status_code(403),
                    );
                    continue;
                }
                let supplied = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("X-Synthcode-Token"))
                    .map(|h| h.value.as_str());
                if supplied != Some(token.as_str()) {
                    let _ = req.respond(
                        tiny_http::Response::from_string(r#"{"ok":false,"error":"invalid token"}"#)
                            .with_status_code(403),
                    );
                    continue;
                }
                const MAX_CMD_BODY: usize = 256 * 1024;
                let mut body_bytes = Vec::new();
                let mut limited = req.as_reader().take((MAX_CMD_BODY + 1) as u64);
                if limited.read_to_end(&mut body_bytes).is_err() {
                    let _ = req.respond(
                        tiny_http::Response::from_string(
                            r#"{"ok":false,"error":"failed to read body"}"#,
                        )
                        .with_status_code(400),
                    );
                    continue;
                }
                if body_bytes.len() > MAX_CMD_BODY {
                    let _ = req.respond(
                        tiny_http::Response::from_string(
                            r#"{"ok":false,"error":"request body too large"}"#,
                        )
                        .with_status_code(413),
                    );
                    continue;
                }
                let body = match String::from_utf8(body_bytes) {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = req.respond(
                            tiny_http::Response::from_string(
                                r#"{"ok":false,"error":"invalid utf-8 body"}"#,
                            )
                            .with_status_code(400),
                        );
                        continue;
                    }
                };
                match serde_json::from_str::<HarnessCommand>(&body) {
                    Ok(cmd) => {
                        if matches!(cmd, HarnessCommand::CancelTurn) {
                            cancel_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            hub.flush_audio();
                        } else if matches!(cmd, HarnessCommand::StopSpeech) {
                            hub.flush_audio();
                        }
                        on_command.lock().expect("cmd queue").push(cmd);
                        let _ = req.respond(tiny_http::Response::from_string(r#"{"ok":true}"#));
                    }
                    Err(e) => {
                        let msg = serde_json::json!({
                            "ok": false,
                            "error": e.to_string(),
                        })
                        .to_string();
                        let _ = req
                            .respond(tiny_http::Response::from_string(msg).with_status_code(400));
                    }
                }
            }
            _ => {
                let _ = req
                    .respond(tiny_http::Response::from_string("not found").with_status_code(404));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_sse_and_audio_hub_work() {
        let cfg = Config::default();
        let h = health_payload(&cfg);
        assert_eq!(h.status, "ok");
        assert_eq!(h.default_voice, "Zoey");
        assert_eq!(h.stt_model, "moonshine-base");
        assert!(h.voice_count >= 30);
        assert!(INDEX_HTML.contains("EventSource(withToken('/api/events'))"));
        assert!(INDEX_HTML.contains("X-Synthcode-Token"));

        let hub = EventHub::new();
        hub.push_event(HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "hi".into(),
        });
        hub.push_event(HarnessEvent::AudioChunk {
            seq: 1,
            sample_rate: 24_000,
            pcm_i16: vec![1, -1],
        });
        let sse = hub.drain_sse();
        assert!(sse.contains("token_delta"));
        assert!(!sse.contains("audio_chunk"));
        assert_eq!(hub.drain_pcm_le_bytes().len(), 4);

        // Broadcast: two independent SSE clients each receive every event.
        let mut c1 = 0u64;
        let mut c2 = 0u64;
        assert!(hub.read_sse_from(&mut c1).contains("token_delta"));
        assert!(hub.read_sse_from(&mut c2).contains("token_delta"));
        assert!(hub.read_sse_from(&mut c1).is_empty());
        assert!(is_loopback_origin("http://127.0.0.1:7878"));
        assert!(is_loopback_origin("http://localhost:7878"));
        assert!(!is_loopback_origin("http://localhost.evil.com"));
        assert!(!is_loopback_origin("http://127.0.0.1.evil.com"));
    }

    #[test]
    fn event_hub_broadcasts_to_two_clients_without_stealing() {
        let hub = EventHub::new();
        hub.push_event(HarnessEvent::TurnStarted { turn_id: 1 });
        hub.push_event(HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "hello".into(),
        });

        let mut c1 = 0u64;
        let mut c2 = 0u64;
        let s1 = hub.read_sse_from(&mut c1);
        let s2 = hub.read_sse_from(&mut c2);

        assert!(s1.contains("turn_started"));
        assert!(s1.contains("token_delta"));
        assert!(s2.contains("turn_started"));
        assert!(s2.contains("token_delta"));
        // Neither read steals from the other; cursors advanced independently.
        assert!(hub.read_sse_from(&mut c1).is_empty());
        assert!(hub.read_sse_from(&mut c2).is_empty());

        // New event is seen by both from their own cursor.
        hub.push_event(HarnessEvent::TurnFinished {
            turn_id: 1,
            summary: "done".into(),
            stats: synthcode_channels::TurnStats::default(),
        });
        let n1 = hub.read_sse_from(&mut c1);
        let n2 = hub.read_sse_from(&mut c2);
        assert!(n1.contains("turn_finished"));
        assert!(n2.contains("turn_finished"));
    }

    #[test]
    fn sse_frames_include_ids_and_last_event_id_replay_skips_delivered() {
        let hub = EventHub::new();
        hub.push_event(HarnessEvent::TurnStarted { turn_id: 7 });
        hub.push_event(HarnessEvent::TokenDelta {
            turn_id: 7,
            text: "x".into(),
        });

        let mut cursor = 0u64;
        let first = hub.read_sse_from(&mut cursor);
        assert!(first.contains("id: 0\n"));
        assert!(first.contains("id: 1\n"));
        assert!(first.contains("data: {"));

        // Simulate Last-Event-ID: 0 from the client -> server resumes at 1.
        let mut resume_cursor = 0u64 + 1;
        let replay = hub.read_sse_from(&mut resume_cursor);
        assert!(!replay.contains("turn_started"));
        assert!(replay.contains("token_delta"));
        assert!(replay.contains("id: 1\n"));

        // Already delivered; nothing more.
        assert!(hub.read_sse_from(&mut resume_cursor).is_empty());
    }

    #[test]
    fn audio_chunk_not_in_sse_but_available_for_audio_stream() {
        let hub = EventHub::new();
        hub.push_event(HarnessEvent::AudioChunk {
            seq: 42,
            sample_rate: 24_000,
            pcm_i16: vec![100, -100, 200],
        });
        hub.push_event(HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "after".into(),
        });

        let mut cursor = 0u64;
        let sse = hub.read_sse_from(&mut cursor);
        assert!(!sse.contains("audio_chunk"));
        assert!(!sse.contains("pcm_i16"));
        assert!(sse.contains("token_delta"));

        let pcm = hub.drain_pcm_le_bytes();
        assert_eq!(pcm.len(), 6);
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 100);
        assert_eq!(i16::from_le_bytes([pcm[2], pcm[3]]), -100);
        assert_eq!(i16::from_le_bytes([pcm[4], pcm[5]]), 200);
    }

    #[test]
    fn health_payload_reflects_configured_provider_and_model() {
        let mut cfg = Config::default();
        cfg.provider.default = "openai".to_string();
        cfg.provider.openai.model = "gpt-test-model".to_string();

        let h = health_payload(&cfg);
        assert_eq!(h.status, "ok");
        assert_eq!(h.provider, "openai");
        assert_eq!(h.model, "gpt-test-model");
        assert_eq!(h.mode, "ask");
    }

    #[test]
    fn sse_serializes_session_mode_provider_events() {
        let hub = EventHub::new();
        hub.push_event(HarnessEvent::SessionLoaded {
            session_id: "session-42".into(),
            entries: vec![synthcode_channels::SessionEntryPayload {
                timestamp_secs: 1,
                kind: "user".into(),
                text: "hello".into(),
            }],
        });
        hub.push_event(HarnessEvent::ModeChanged { mode: synthcode_channels::Mode::AutoEdit });
        hub.push_event(HarnessEvent::ProviderChanged { provider_id: "openai".into(), model: "gpt-5".into(), has_api_key: Some(true) });

        let mut cursor = 0u64;
        let sse = hub.read_sse_from(&mut cursor);
        assert!(sse.contains("\"type\":\"session_loaded\""));
        assert!(sse.contains("\"session_id\":\"session-42\""));
        assert!(sse.contains("\"entries\""));
        assert!(sse.contains("\"kind\":\"user\""));
        assert!(sse.contains("\"type\":\"mode_changed\""));
        assert!(sse.contains("\"mode\":\"auto-edit\""));
        assert!(sse.contains("\"type\":\"provider_changed\""));
        assert!(sse.contains("\"provider_id\":\"openai\""));
        assert!(sse.contains("\"model\":\"gpt-5\""));
        assert!(sse.contains("\"has_api_key\":true"));

        // UI handlers present
        assert!(INDEX_HTML.contains("msg.type === 'session_loaded'"));
        assert!(INDEX_HTML.contains("msg.type === 'mode_changed'"));
        assert!(INDEX_HTML.contains("msg.type === 'provider_changed'"));
        assert!(INDEX_HTML.contains("VOICE ERROR"));
        assert!(INDEX_HTML.contains("STT ERROR"));
        assert!(INDEX_HTML.contains("provider-key-indicator"));
    }

    #[test]
    fn set_provider_json_with_api_key_deserializes() {
        let cmd: HarnessCommand = serde_json::from_str(
            r#"{"type":"set_provider","provider_id":"openai","model":"gpt-5","api_key":"sk-test"}"#,
        )
        .unwrap();
        match cmd {
            HarnessCommand::SetProvider { provider_id, model, api_key } => {
                assert_eq!(provider_id, "openai");
                assert_eq!(model.as_deref(), Some("gpt-5"));
                assert_eq!(api_key.as_deref(), Some("sk-test"));
            }
            other => panic!("unexpected: {other:?}"),
        }

        let cmd2: HarnessCommand = serde_json::from_str(
            r#"{"type":"set_provider","provider_id":"openai","model":"gpt-5","api_key":null}"#,
        )
        .unwrap();
        match cmd2 {
            HarnessCommand::SetProvider { api_key, .. } => assert_eq!(api_key, None),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn html_nonce_is_replaced_and_csp_is_strict_per_response() {
        let n1 = generate_nonce();
        let n2 = generate_nonce();
        assert_ne!(n1, n2, "two nonces must differ");

        let html = render_index_html("tok123", "bear456", &n1);
        assert!(!html.contains("__SYNTHCODE_NONCE__"));
        assert!(!html.contains("__SYNTHCODE_TOKEN__"));
        assert!(!html.contains("__SYNTHCODE_BEARER__"));
        assert!(html.contains("nonce=\""));
        assert!(html.contains(&format!(r#"<script type="module" nonce="{n1}">"#)));
        assert!(html.contains(&format!(r#"<style nonce="{n1}">"#)));
        assert!(html.contains("tok123"));
        assert!(html.contains("bear456"));
        assert!(!html.contains("style=\""), "static HTML must not use inline style attributes");

        let csp = csp_header_value(&n1);
        assert!(csp.contains(&format!("nonce-{n1}")));
        assert!(!csp.contains("unsafe-inline"));
        assert!(!csp.contains("unsafe-eval"));
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("script-src 'nonce-"));
        assert!(csp.contains("style-src 'nonce-"));
        assert!(csp.contains("connect-src 'self'"));
        assert!(csp.contains("object-src 'none'"));
        assert!(csp.contains("frame-ancestors 'none'"));
    }

    #[test]
    fn host_validation_allows_loopback_and_rejects_foreign() {
        assert!(is_allowed_host(Some("127.0.0.1:7878"), "127.0.0.1:7878", false));
        assert!(is_allowed_host(Some("localhost:7878"), "127.0.0.1:7878", false));
        assert!(is_allowed_host(Some("[::1]:7878"), "127.0.0.1:7878", false));
        assert!(is_allowed_host(Some("::1"), "127.0.0.1:7878", false));
        assert!(!is_allowed_host(Some("localhost.evil.com"), "127.0.0.1:7878", false));
        assert!(!is_allowed_host(Some("evil.example.com:7878"), "127.0.0.1:7878", false));
        assert!(!is_allowed_host(Some("evil.example.com"), "127.0.0.1:7878", false));
        assert!(!is_allowed_host(None, "127.0.0.1:7878", false));
    }

    #[test]
    fn host_validation_allows_configured_remote_host_only_with_auth() {
        let bind = "192.168.1.10:8787";
        assert!(!is_allowed_host(Some("192.168.1.10:8787"), bind, false));
        assert!(is_allowed_host(Some("192.168.1.10:8787"), bind, true));
        assert!(is_allowed_host(Some("192.168.1.10"), bind, true));
        assert!(!is_allowed_host(Some("evil.example.com:8787"), bind, true));
        // loopback still allowed
        assert!(is_allowed_host(Some("localhost:8787"), bind, true));
    }

    fn spawn_test_server_with_hub(
        bearer_token: Option<String>,
    ) -> (
        String,
        std::thread::JoinHandle<()>,
        Arc<std::sync::atomic::AtomicBool>,
        EventHub,
    ) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = match server.server_addr() {
            tiny_http::ListenAddr::IP(sa) => sa.to_string(),
            _ => panic!("unexpected listen addr"),
        };
        let bind_addr = addr.clone();
        let hub = EventHub::new();
        let hub_for_server = hub.clone();
        let on_command: Arc<Mutex<Vec<HarnessCommand>>> = Arc::new(Mutex::new(Vec::new()));
        let cancel_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_flag2 = cancel_flag.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_on(
                server,
                &bind_addr,
                Config::default(),
                hub_for_server,
                on_command,
                cancel_flag2,
                bearer_token,
            );
        });
        (addr, handle, cancel_flag, hub)
    }

    fn spawn_test_server(
        bearer_token: Option<String>,
    ) -> (String, std::thread::JoinHandle<()>, Arc<std::sync::atomic::AtomicBool>) {
        let (addr, handle, flag, _hub) = spawn_test_server_with_hub(bearer_token);
        (addr, handle, flag)
    }

    fn http_request(addr: &str, req: &str) -> (u16, String, String) {
        use std::io::{Read as _, Write as _};
        use std::net::TcpStream;
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        let mut header_end: Option<usize> = None;
        let mut content_len: Option<usize> = None;
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let headers = String::from_utf8_lossy(&buf[..pos]).to_string();
                            content_len = headers.lines().find_map(|l| {
                                let lower = l.to_lowercase();
                                lower
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            });
                            // No content-length: keep reading until EOF/timeout (connection close or chunked).
                            if content_len.is_none() {
                                // fall through to read until EOF
                            }
                        }
                    }
                    if let (Some(hend), Some(cl)) = (header_end, content_len) {
                        if buf.len() >= hend + cl {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let resp = String::from_utf8_lossy(&buf).to_string();
        let (headers, body) = resp
            .split_once("\r\n\r\n")
            .map(|(h, b)| (h.to_string(), b.to_string()))
            .unwrap_or((resp.clone(), String::new()));
        let status = headers
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        (status, headers, body)
    }

    #[test]
    fn bearer_auth_required_on_all_api_routes_and_index() {
        let (addr, _handle, _flag) = spawn_test_server(Some("secret-token".to_string()));
        let routes = [
            ("GET", "/"),
            ("GET", "/index.html"),
            ("GET", "/api/health"),
            ("GET", "/api/files"),
            ("GET", "/api/voices"),
            ("GET", "/api/events"),
            ("GET", "/api/audio/stream"),
        ];
        for (method, path) in routes {
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            );
            let (status, _h, body) = http_request(&addr, &req);
            assert_eq!(status, 401, "{method} {path} should require bearer auth");
            assert!(body.contains("unauthorized"), "{method} {path} body: {body}");
        }

        // POST /api/command without token
        let body = r#"{"type":"cancel_turn"}"#;
        let req = format!(
            "POST /api/command HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let (status, _h, resp_body) = http_request(&addr, &req);
        assert_eq!(status, 401, "POST /api/command should require bearer auth");
        assert!(resp_body.contains("unauthorized"));

        // With bearer token it should pass auth (health returns 200)
        let req = "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-token\r\nConnection: close\r\n\r\n";
        let (status, _h, body) = http_request(&addr, req);
        assert_eq!(status, 200);
        assert!(body.contains("\"status\":\"ok\""));

        // Index with bearer token should return 200 and nonce/CSP
        let req = "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-token\r\nConnection: close\r\n\r\n";
        let (status, headers, body) = http_request(&addr, req);
        assert_eq!(status, 200);
        assert!(headers.to_lowercase().contains("content-security-policy:"));
        assert!(headers.contains("nonce-"));
        assert!(!headers.contains("unsafe-inline"));
        assert!(!body.contains("__SYNTHCODE_NONCE__"));
        // should not leak the real bearer into an unauthorized response; but this is authorized.
        assert!(body.contains("secret-token"));
    }

    #[test]
    fn post_command_body_over_limit_returns_413() {
        let (addr, _handle, _flag) = spawn_test_server(None);
        let big = "a".repeat(256 * 1024 + 1);
        let req = format!(
            "POST /api/command HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nX-Synthcode-Token: wrong\r\nContent-Length: {}\r\n\r\n{}",
            big.len(),
            big
        );
        // Note: token will be wrong, but we need to check body size handling. The token is generated
        // inside serve_on, so we can't know it. Instead test via a server where we fetch the token
        // from the index first.
        let _ = req;
        // Get token from index page
        let (status, _h, index_body) = http_request(&addr, "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        assert_eq!(status, 200);
        let token_marker = "const TOKEN = \"";
        let start = index_body.find(token_marker).expect("token marker") + token_marker.len();
        let end = index_body[start..].find('"').unwrap() + start;
        let token = &index_body[start..end];

        let big_body = "x".repeat(256 * 1024 + 1);
        let req = format!(
            "POST /api/command HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nOrigin: http://127.0.0.1\r\nX-Synthcode-Token: {token}\r\nContent-Length: {}\r\n\r\n{}",
            big_body.len(),
            big_body
        );
        let (status, _h, body) = http_request(&addr, &req);
        assert_eq!(status, 413);
        assert!(body.contains("request body too large"));
    }

    #[test]
    fn host_header_validation_rejects_foreign_host() {
        let (addr, _handle, _flag) = spawn_test_server(None);
        let req = "GET /api/health HTTP/1.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n";
        let (status, _h, body) = http_request(&addr, req);
        assert_eq!(status, 403);
        assert!(body.contains("host not allowed"));

        // loopback host with port is accepted
        let req = format!("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", addr.split(':').next_back().unwrap());
        let (status, _h, body) = http_request(&addr, &req);
        assert_eq!(status, 200);
        assert!(body.contains("\"status\":\"ok\""));
    }

    fn read_until_contains(
        stream: &mut std::net::TcpStream,
        needle: &[u8],
        timeout: Duration,
    ) -> Vec<u8> {
        use std::io::Read as _;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(needle.len()).any(|w| w == needle) {
                        break;
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        buf
    }

    fn connect_raw(addr: &str, request: &str) -> std::net::TcpStream {
        use std::io::Write as _;
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        stream
    }

    #[test]
    fn sse_stream_headers_flush_promptly_and_events_reach_two_clients() {
        let (addr, _handle, _flag, hub) = spawn_test_server_with_hub(None);
        let req = format!(
            "GET /api/events HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        );
        let mut c1 = connect_raw(&addr, &req);
        let mut c2 = connect_raw(&addr, &req);

        let h1 = read_until_contains(&mut c1, b"\r\n\r\n", Duration::from_secs(2));
        let h2 = read_until_contains(&mut c2, b"\r\n\r\n", Duration::from_secs(2));
        let hs1 = String::from_utf8_lossy(&h1).to_string();
        let hs2 = String::from_utf8_lossy(&h2).to_string();
        assert!(hs1.starts_with("HTTP/1.1 200"), "c1 headers: {hs1}");
        assert!(hs2.starts_with("HTTP/1.1 200"), "c2 headers: {hs2}");
        assert!(hs1.to_lowercase().contains("content-type: text/event-stream"), "c1: {hs1}");
        assert!(hs2.to_lowercase().contains("content-type: text/event-stream"), "c2: {hs2}");

        // Push after headers were received (proves headers flushed without event) then deliver to both.
        hub.push_event(HarnessEvent::TurnStarted { turn_id: 42 });

        let b1 = read_until_contains(&mut c1, b"turn_started", Duration::from_secs(2));
        let b2 = read_until_contains(&mut c2, b"turn_started", Duration::from_secs(2));
        let s1 = String::from_utf8_lossy(&b1).to_string();
        let s2 = String::from_utf8_lossy(&b2).to_string();
        assert!(s1.contains("data:"), "c1 missing data: {s1}");
        assert!(s1.contains("turn_started"), "c1 missing event: {s1}");
        assert!(s2.contains("data:"), "c2 missing data: {s2}");
        assert!(s2.contains("turn_started"), "c2 missing event: {s2}");
    }

    #[test]
    fn audio_stream_headers_flush_promptly_and_pcm_bytes_arrive() {
        let (addr, _handle, _flag, hub) = spawn_test_server_with_hub(None);
        let req = "GET /api/audio/stream HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        let mut c1 = connect_raw(&addr, req);
        let headers = read_until_contains(&mut c1, b"\r\n\r\n", Duration::from_secs(2));
        let hs = String::from_utf8_lossy(&headers).to_string();
        assert!(hs.starts_with("HTTP/1.1 200"), "headers: {hs}");
        assert!(hs.to_lowercase().contains("content-type: audio/l16"), "headers: {hs}");

        hub.push_event(HarnessEvent::AudioChunk {
            seq: 1,
            sample_rate: 24_000,
            pcm_i16: vec![100, -100, 200],
        });

        // The raw PCM bytes (little-endian i16) will appear in the chunked body.
        // 100i16 LE = [100, 0], -100i16 LE = [156, 255], 200i16 LE = [200, 0]
        let needle = [100u8, 0u8, 156u8, 255u8, 200u8, 0u8];
        let body = read_until_contains(&mut c1, &needle, Duration::from_secs(2));
        assert!(body.windows(needle.len()).any(|w| w == needle), "pcm bytes not found in stream output (len={})", body.len());
    }
}
