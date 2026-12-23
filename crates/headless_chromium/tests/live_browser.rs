//! Drives a real browser through what a tab does with it. Needs the program in
//! `ZODE_TEST_CHROMIUM`:
//! `ZODE_TEST_CHROMIUM=/path/to/chrome cargo test -p headless_chromium -- --ignored --nocapture`
#![cfg(unix)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use headless_chromium::{
    Area, Browser, Cookie, DialogKind, KeyInput, Launch, Modifiers, MouseButton, MouseInput,
    MouseKind, Page, PageOptions, PageSignal, SameSite, WheelInput,
};
use serde_json::{Value, json};

const HOME: &str = r#"<!doctype html><meta charset=utf-8><title>Home</title>
<style>body{margin:0;height:3000px;font:14px sans-serif}
*{box-sizing:border-box}
#button,#confirm,#input,#select,#file,#popup,#download,#mark{position:absolute;left:10px;width:200px;height:30px;margin:0}
#button{top:10px}#input{top:50px}#select{top:90px}#confirm{top:130px}#file{top:170px}
#popup{top:210px}#download{top:250px}#mark{top:290px;width:50px;background:#00f}
#spin{position:absolute;left:300px;top:10px;width:400px;height:400px}
iframe{position:absolute;left:300px;top:450px;width:200px;height:60px;border:0}</style>
<button id=button onclick="this.style.background='#f00';window.clickedAt=[event.clientX,event.clientY];ipc.postMessage('clicked')">press</button>
<input id=input>
<select id=select onchange="ipc.postMessage('chose '+this.value)">
<option value=a>Alpha</option><optgroup label=Greek><option value=b disabled>Beta</option><option value=g>Gamma</option></optgroup></select>
<button id=confirm onclick="ipc.postMessage('answered '+confirm('sure?'))">ask</button>
<input id=file type=file multiple onchange="ipc.postMessage('files '+[...this.files].map(f=>f.name).join(','))">
<a id=popup href="/popup" target=_blank>new window</a>
<a id=download href="/file">save</a>
<div id=mark onmousedown="this.style.background=this.style.background?'':'#0a0'"></div><div id=spin></div>
<iframe src="/inner"></iframe>"#;

const SECOND: &str = "<!doctype html><title>Second</title><p>second page";
const INNER: &str = "<!doctype html><script>window.ipc&&ipc.postMessage('inner');\
                     window.__zodeIpc&&__zodeIpc('raw inner')</script>";
const EDIT: &str = r#"<!doctype html><meta charset=utf-8><title>Edit</title>
<input id=input><div id=rich contenteditable></div><div id=host></div>
<script>
window.seen=[];
addEventListener('keydown',e=>seen.push('down '+e.key+(e.defaultPrevented?' prevented':'')));
addEventListener('keyup',e=>seen.push('up '+e.key));
for(const type of ['copy','cut'])addEventListener(type,()=>seen.push(type));
addEventListener('paste',e=>seen.push('paste '+e.clipboardData.getData('text/plain')));
addEventListener('message',e=>seen.push('heard '+e.data));
host.attachShadow({mode:'open'}).innerHTML='<input>';
</script>"#;
const FIELD: &str = r#"<!doctype html><body style=margin:0>
<input style="width:200px;height:60px" oninput="parent.postMessage(this.value,'*')">
<script>if(location.search==='?taking')addEventListener('keydown',e=>{if(e.ctrlKey)e.preventDefault()})</script>"#;

/// Closed roots inside one another that pass the focus on, deeper than the
/// editor looks, with a frame or a field of the page's own at the bottom.
const DEEP: &str = r#"<!doctype html><title>Deep</title><body style=margin:0>
<div id=outer style="position:fixed;left:0;top:0;width:200px;height:60px"></div>
<script>
window.seen=[];
addEventListener('message',e=>seen.push('heard '+e.data));
addEventListener('paste',e=>seen.push('paste '+e.clipboardData.getData('text/plain')),true);
let host=outer;
for(let depth=0;depth<33;depth++){
  const root=host.attachShadow({mode:'closed',delegatesFocus:true});
  host=document.createElement('div');host.style.cssText='width:200px;height:60px';
  if(depth<32){root.append(host);continue}
  const at=new URLSearchParams(location.search).get('at');
  if(at){root.innerHTML=`<iframe style="border:0;width:200px;height:60px" src="${at}/field"></iframe>`}
  else{root.innerHTML='<input style="width:200px;height:60px">';window.bottom=root.querySelector('input')}
}
</script>"#;
/// Starts a download and closes itself before it ends.
const LEAVING: &str = r#"<!doctype html><title>Leaving</title>
<a id=go style="position:fixed;left:0;top:0;width:100px;height:50px">go</a>
<script>go.href=location.search==='?for-good'?'/slow':'/later';go.onclick=()=>setTimeout(()=>window.close(),800)</script>"#;
/// Saves ten files, loads itself again and tries ten more.
const AGAIN: &str = r#"<!doctype html><script>
const round=+sessionStorage.round||0;sessionStorage.round=round+1;
addEventListener('load',async()=>{
  for(let i=0;i<10;i++){const a=document.createElement('a');a.href=URL.createObjectURL(new Blob(['x']));
    a.download=round+'-'+i;a.click();await new Promise(done=>setTimeout(done,50))}
  if(round===0)setTimeout(()=>location.reload(),500);else setTimeout(()=>window.done=true,1000)});
</script>"#;
/// Opens windows every way a page can; `ran` counts what one of them ran.
const OPENER: &str = r#"<!doctype html><title>Opener</title><body style=margin:0>
<button id=go style="position:fixed;left:0;top:0;width:100px;height:40px">go</button>
<button id=count style="position:fixed;left:0;top:50px;width:100px;height:40px">count</button>
<a id=link target=_blank href="/popped?link" style="position:fixed;left:0;top:100px">link</a>
<a id=owned target=_blank rel=opener href="/popped?owned" style="position:fixed;left:0;top:130px">owned</a>
<button id=leave style="position:fixed;left:0;top:160px;width:100px;height:40px">leave</button>
<button id=apart style="position:fixed;left:0;top:210px;width:100px;height:40px">apart</button>
<a id=held href="/popped?ctrl" style="position:fixed;left:0;top:260px">held</a>
<script>
window.clicks=0;window.ran=0;window.what='/popped?button';
go.onclick=()=>{window.w=window.open(what)};
count.onclick=()=>parent.postMessage(++clicks,'*');
leave.onclick=()=>{window.open('/popped?leaving');window.close()};
apart.onclick=()=>{window.open('/popped?apart','_blank','noopener')};
if(window===top)addEventListener('message',e=>window.heard=e.data);
</script>"#;
const POPPED: &str = r#"<!doctype html><script>if(window.opener)try{opener.ran++}catch{}
fetch('/popped-ran'+location.search)</script>popped"#;

/// Saves a file once, from a frame inside it if asked to.
const SAVER: &str = r#"<!doctype html><script>
if(location.search==='?inside')document.write('<iframe src="/saver"></iframe>');
else addEventListener('load',()=>setTimeout(()=>{const a=document.createElement('a');
  a.href=URL.createObjectURL(new Blob(['x']));a.download='framed.txt';document.body.append(a);a.click()},800));
</script>"#;

/// Frames of another site inside closed roots, with names that hide what the
/// document would say about its focus.
const HIDDEN: &str = r#"<!doctype html><title>Hidden</title><body style=margin:0>
<img name=activeElement><img name=hasFocus><img name=documentElement><img name=body>
<div id=plain style="position:fixed;left:10px;top:10px;width:200px;height:60px"></div>
<div id=delegates style="position:fixed;left:10px;top:100px;width:200px;height:60px"></div>
<div id=editable contenteditable style="position:fixed;left:10px;top:190px;width:200px;height:60px"></div>
<div id=own style="position:fixed;left:10px;top:280px"></div>
<form id=named style="position:fixed;left:10px;top:340px" tabindex=0><input name=matches><input name=localName><input name=shadowRoot></form>
<script>
window.seen=[];
addEventListener('message',e=>seen.push('heard '+e.data));
addEventListener('paste',e=>seen.push('paste '+e.clipboardData.getData('text/plain')),true);
const field=location.origin.replace('127.0.0.1','localhost')+'/field';
for(const [host,options] of [[plain,{mode:'closed'}],[delegates,{mode:'closed',delegatesFocus:true}],[editable,{mode:'closed'}]]){
  host.attachShadow(options).innerHTML=`<iframe style="border:0;width:200px;height:60px" src="${field}"></iframe>`;
}
const root=own.attachShadow({mode:'closed'});root.innerHTML='<input id=deep>';
window.deep=root.querySelector('input');
</script>"#;
const COPY: &str = r#"<!doctype html><meta charset=utf-8><title>Copy</title>
<input id=text><input id=email type=email><input id=number type=number><input id=secret type=password>
<input id=fixed readonly><textarea id=area></textarea><div id=rich contenteditable></div>
<p id=words>words of the page</p><input id=theirs><div id=shut></div><div id=opened></div>
<script>
window.seen=[];
for(const type of ['copy','cut'])addEventListener(type,()=>seen.push(type));
theirs.addEventListener('copy',e=>{e.preventDefault();e.clipboardData.setData('text/plain','what the page says')});
theirs.addEventListener('cut',e=>{e.preventDefault();e.clipboardData.setData('text/plain','what the page cuts')});
shut.attachShadow({mode:'closed'}).innerHTML='<input value=closed>';
opened.attachShadow({mode:'open'}).innerHTML='<input value=opened>';
window.shutField=(()=>{const host=document.createElement('div');document.body.append(host);
  const root=host.attachShadow({mode:'closed'});root.innerHTML='<input value=inside>';return root.querySelector('input')})();
</script>"#;
const STORE: &str = r#"<!doctype html><title>Store</title><script>
window.keep=async()=>{localStorage.k='v';document.cookie='c=1;max-age=999';
  await new Promise(done=>{const open=indexedDB.open('db');open.onupgradeneeded=()=>open.result.createObjectStore('s');
    open.onsuccess=()=>{open.result.close();done()}});
  (await caches.open('x')).put('/x',new Response('y'));window.kept=true};
window.read=async()=>{window.found=[localStorage.k??null,document.cookie,(await indexedDB.databases()).length,(await caches.keys()).length]};
addEventListener('message',e=>{window.framed=e.data});
if(location.search.startsWith('?frame'))parent.postMessage(localStorage.k??null,'*');
if(location.search==='?frame-keep')localStorage.k='v';
</script>"#;
const POPUPS: &str = r#"<!doctype html><title>Popups</title>
<a id=link href="/second" style="position:fixed;left:0;top:100px">a link</a>
<button id=many style="position:fixed;left:0;top:0;width:100px;height:50px">many</button>
<script>
window.forge=()=>{for(let i=0;i<5;i++)link.dispatchEvent(new MouseEvent('click',{ctrlKey:true,bubbles:true,cancelable:true}))};
many.onclick=()=>{forge();window.open('/second?one');window.open('/second?two')};
</script>"#;
const SAVES: &str = r#"<!doctype html><title>Saves</title>
<button id=again style="position:fixed;left:0;top:0;width:100px;height:50px">again</button>
<a id=slow href="/slow" style="position:fixed;left:0;top:100px">slow</a>
<script>
window.save=count=>{let n=0;const timer=setInterval(()=>{const a=document.createElement('a');
  a.href=URL.createObjectURL(new Blob(['x']));a.download='f.txt';document.body.append(a);a.click();
  if(++n===count){clearInterval(timer);window.saved=true}},60)};
again.onclick=()=>{};
</script>"#;

/// Holds a frame of another site, and passes on what it says.
const ASKING: &str = r#"<!doctype html><title>Asking</title><body style=margin:0><script>
addEventListener('message',e=>ipc.postMessage(e.data));
const frame=document.createElement('iframe');
frame.style.cssText='position:fixed;left:0;top:0;width:300px;height:350px;border:0';
frame.src=location.origin.replace('127.0.0.1','localhost')+'/asks';document.body.append(frame);
</script>"#;
const ASKS: &str = r#"<!doctype html><title>Asks</title><body style=margin:0>
<style>button,input,a{position:absolute;left:0;width:100px;height:40px;margin:0}</style>
<button style=top:0 onclick="alert('from a frame');tell('alerted')">alert</button>
<button style=top:50px onclick="tell('confirmed '+confirm('sure?'))">confirm</button>
<button style=top:100px onclick="tell('prompted '+prompt('name?','me'))">prompt</button>
<input type=file style=top:150px onchange="tell('files '+[...this.files].map(f=>f.name).join(','))">
<button style=top:200px onclick="window.open('/second?framed')">open</button>
<a style=top:250px href="/second?linked">link</a>
<button style=top:300px onclick="tell('hit')">hit</button>
<script>const tell=text=>parent.postMessage(text,'*')</script>"#;

/// Never lets go of its process for a while.
const BUSY: &str =
    r#"<script>setTimeout(()=>{const end=Date.now()+15000;while(Date.now()<end){}},100)</script>"#;

/// Serves the test pages and remembers what was asked for, with which agent.
fn serve() -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = format!("http://{}", listener.local_addr().expect("an address"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().expect("a stream")).lines();
                let Some(Ok(first)) = lines.next() else {
                    return;
                };
                let path = first.split(' ').nth(1).unwrap_or_default().to_string();
                let route = path.split('?').next().unwrap_or_default().to_string();
                let mut agent = String::new();
                for line in lines {
                    let Ok(line) = line else { return };
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("User-Agent: ") {
                        agent = value.to_string();
                    }
                }
                seen.lock().expect("requests").push((path.clone(), agent));
                if path == "/slow" {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                              Content-Disposition: attachment\r\nContent-Length: 1000000\r\n\r\n",
                        )
                        .ok();
                    // Enough for the browser to begin.
                    stream.write_all(&[b'x'; 200 * 1024]).ok();
                    stream.flush().ok();
                    std::thread::sleep(Duration::from_secs(20));
                    return;
                }
                if route == "/later" {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                              Content-Disposition: attachment\r\nContent-Length: 409600\r\n\r\n",
                        )
                        .ok();
                    stream.write_all(&[b'x'; 200 * 1024]).ok();
                    stream.flush().ok();
                    std::thread::sleep(Duration::from_millis(1500));
                    stream.write_all(&[b'x'; 200 * 1024]).ok();
                    return;
                }
                let (body, extra) = match route.as_str() {
                    "/" => (HOME, ""),
                    "/second" => (SECOND, ""),
                    "/inner" => (INNER, ""),
                    "/edit" => (EDIT, ""),
                    "/field" => (FIELD, ""),
                    "/hidden" => (HIDDEN, ""),
                    "/copy" => (COPY, ""),
                    "/store" => (STORE, ""),
                    "/popups" => (POPUPS, ""),
                    "/saves" => (SAVES, ""),
                    "/busy" => (BUSY, ""),
                    "/deep" => (DEEP, ""),
                    "/leaving" => (LEAVING, ""),
                    "/saver" => (SAVER, ""),
                    "/again" => (AGAIN, ""),
                    "/opener" => (OPENER, ""),
                    "/popped" => (POPPED, ""),
                    "/asking" => (ASKING, ""),
                    "/asks" => (ASKS, ""),
                    "/file" => (
                        "saved by the page",
                        "Content-Disposition: attachment; filename=\"report.txt\"\r\n",
                    ),
                    _ => ("", ""),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n{extra}\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).ok();
            });
        }
    });
    (address, requests)
}

fn wait<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        sender.send(futures::executor::block_on(future)).ok();
    });
    receiver
        .recv_timeout(Duration::from_secs(40))
        .expect("an answer in time")
}

fn answer<T: Send + 'static>(
    receiver: futures::channel::oneshot::Receiver<anyhow::Result<T>>,
) -> T {
    wait(receiver).expect("answered").expect("succeeded")
}

struct Tab {
    page: Page,
    signals: UnboundedReceiver<PageSignal>,
    /// What arrived and no step has claimed, frames aside.
    log: Vec<PageSignal>,
    frame: Option<(u32, u32)>,
    frames: usize,
}

impl Tab {
    fn open(browser: &Browser, url: &str, downloads: &Path) -> Self {
        let browser = browser.clone();
        let options = PageOptions {
            url: url.to_string(),
            size: (800, 600),
            scale: 1.,
            user_agent: None,
            scripts: vec![
                "if (window === window.top) window.ipc.postMessage('early ' + document.readyState)"
                    .into(),
            ],
            downloads: downloads.to_path_buf(),
        };
        let (page, signals) = wait(async move { browser.new_page(options).await }).expect("a page");
        Self {
            page,
            signals,
            log: Vec::new(),
            frame: None,
            frames: 0,
        }
    }

    /// Reads what has arrived without waiting.
    fn read(&mut self) {
        while let Ok(signal) = self.signals.try_recv() {
            match signal {
                PageSignal::Frame(frame) => {
                    self.frame = Some((frame.width, frame.height));
                    self.frames += 1;
                }
                signal => self.log.push(signal),
            }
        }
    }

    fn until<T>(&mut self, what: &str, mut found: impl FnMut(&mut Self) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.read();
            if let Some(found) = found(self) {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "no {what}; frame {:?}, signals {:?}",
                self.frame,
                self.log
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn signal(&mut self, what: &str, wanted: impl Fn(&PageSignal) -> bool) -> PageSignal {
        self.until(what, |tab| {
            let at = tab.log.iter().position(&wanted)?;
            Some(tab.log.remove(at))
        })
    }

    /// Waits for the message and answers its origin.
    fn message(&mut self, expected: &str) -> String {
        let signal = self.signal(
            expected,
            |signal| matches!(signal, PageSignal::Message { text, .. } if text == expected),
        );
        match signal {
            PageSignal::Message { origin, .. } => origin,
            _ => unreachable!(),
        }
    }

    fn settle(&mut self) {
        let mut seen = self.frames;
        let mut quiet_since = Instant::now();
        while quiet_since.elapsed() < Duration::from_millis(250) {
            self.read();
            if self.frames != seen {
                seen = self.frames;
                quiet_since = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn frame_of(&mut self, size: (u32, u32)) {
        self.until("frame of that size", |tab| {
            (tab.frame == Some(size)).then_some(())
        });
    }

    fn eval(&self, script: &str) -> Value {
        answer(self.page.evaluate(script))
    }

    fn eventually(&mut self, script: &str, expected: Value) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // Refused while the document is being changed for another.
            let value = wait(self.page.evaluate(script)).expect("answered");
            if value.as_ref().is_ok_and(|value| *value == expected) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{script} is {value:?}, not {expected}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The middle of an element, in the page's CSS pixels.
    fn middle(&self, id: &str) -> (f64, f64) {
        let value = self.eval(&format!(
            "(()=>{{const b=document.getElementById('{id}').getBoundingClientRect();\
             return [b.x+b.width/2,b.y+b.height/2]}})()"
        ));
        (value[0].as_f64().expect("x"), value[1].as_f64().expect("y"))
    }

    fn mouse(&self, kind: MouseKind, (x, y): (f64, f64)) {
        let pressed = kind != MouseKind::Move;
        self.page.mouse(MouseInput {
            kind,
            x,
            y,
            button: if pressed {
                MouseButton::Left
            } else {
                MouseButton::None
            },
            buttons: u8::from(kind == MouseKind::Down),
            click_count: u32::from(pressed),
            modifiers: Modifiers::default(),
        });
    }

    fn click_at(&self, at: (f64, f64)) {
        self.mouse(MouseKind::Move, at);
        self.mouse(MouseKind::Down, at);
        self.mouse(MouseKind::Up, at);
    }

    fn click(&self, id: &str) {
        self.click_at(self.middle(id));
    }

    fn press(&self, key: &str, text: Option<&str>, modifiers: Modifiers) {
        for down in [true, false] {
            self.page.key(KeyInput {
                down,
                key: key.to_string(),
                text: text.map(str::to_string),
                repeat: false,
                modifiers,
            });
        }
    }

    fn type_text(&self, text: &str) {
        for character in text.chars() {
            let key = character.to_string();
            self.press(&key, Some(&key), Modifiers::default());
        }
    }
}

fn png_size(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[..4], b"\x89PNG", "a PNG");
    let number = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().expect("four bytes"));
    (number(16), number(20))
}

/// The processes whose command line names `folder`.
fn processes_using(folder: &Path) -> usize {
    let folder = folder.to_string_lossy().into_owned();
    std::fs::read_dir("/proc")
        .expect("/proc")
        .filter_map(|entry| std::fs::read(entry.ok()?.path().join("cmdline")).ok())
        .filter(|line| String::from_utf8_lossy(line).contains(&folder))
        .count()
}

fn none_left(folder: &Path) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while processes_using(folder) > 0 {
        assert!(Instant::now() < deadline, "the browser is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn launch(data_directory: PathBuf) -> Launch {
    let program = std::env::var_os("ZODE_TEST_CHROMIUM")
        .expect("set ZODE_TEST_CHROMIUM to a Chromium-family browser");
    Launch {
        program: program.into(),
        data_directory,
        extra_arguments: Vec::new(),
    }
}

fn start(launch: Launch) -> Browser {
    wait(Browser::launch(launch)).expect("a browser")
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_tab_loads_types_picks_downloads_and_closes() {
    let (address, requests) = serve();
    let temporary = tempfile::tempdir().expect("a folder");
    let data_directory = temporary.path().join("data");
    let downloads = temporary.path().join("downloads");
    std::fs::create_dir(&downloads).expect("a folder");

    let started = Instant::now();
    let browser = start(launch(data_directory.clone()));
    println!(
        "started in {:?}, version {}",
        started.elapsed(),
        browser.version()
    );
    assert!(browser.is_running());
    assert!(browser.version().split('.').count() == 4);

    let home = format!("{address}/");
    let mut tab = Tab::open(&browser, &home, &downloads);
    tab.signal("load start", |s| *s == PageSignal::LoadStarted);
    assert_eq!(tab.message("early loading"), address);
    tab.signal("address", |s| *s == PageSignal::Url(home.clone()));
    tab.signal("title", |s| *s == PageSignal::Title("Home".into()));
    tab.signal("load end", |s| *s == PageSignal::LoadFinished);
    tab.frame_of((800, 600));
    assert!(
        !tab.log
            .iter()
            .any(|s| matches!(s, PageSignal::Message { .. })),
        "a subframe was heard: {:?}",
        tab.log
    );

    let agent = tab.eval("navigator.userAgent");
    assert!(
        !agent.as_str().expect("an agent").contains("Headless"),
        "{agent}"
    );
    assert!(
        requests
            .lock()
            .expect("requests")
            .iter()
            .all(|(_, agent)| !agent.contains("Headless"))
    );
    assert_eq!(
        tab.eval("[typeof __zodeHelper, typeof __zodeIpc, typeof zodeChooseOption]"),
        json!(["undefined", "undefined", "undefined"])
    );

    // Pointer and typing.
    tab.mouse(MouseKind::Move, tab.middle("popup"));
    tab.signal("pointer", |s| *s == PageSignal::Cursor("pointer".into()));
    tab.mouse(MouseKind::Move, tab.middle("input"));
    tab.signal("text cursor", |s| *s == PageSignal::Cursor("text".into()));
    tab.click("input");
    let value = "document.getElementById('input').value";
    tab.type_text("hello wor1d!");
    tab.eventually(value, json!("hello wor1d!"));
    tab.press("Backspace", None, Modifiers::default());
    tab.eventually(value, json!("hello wor1d"));
    let control = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    tab.press("Backspace", None, control);
    tab.eventually(value, json!("hello "));
    tab.press("z", None, control);
    tab.eventually(value, json!("hello wor1d"));
    tab.press("a", None, control);
    tab.eventually(
        "(()=>{const i=document.getElementById('input');return i.selectionEnd-i.selectionStart})()",
        json!(11),
    );
    tab.page.insert_text("xin chào");
    tab.eventually(value, json!("xin chào"));
    tab.press("ArrowLeft", None, control);
    tab.press(
        "Home",
        None,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    tab.press("Delete", None, Modifiers::default());
    tab.eventually(value, json!("chào"));

    // A word an input method is still composing, then committed or given up.
    tab.press("a", None, control);
    tab.press("Delete", None, Modifiers::default());
    tab.eventually(value, json!(""));
    tab.page.compose("tie");
    tab.eventually(value, json!("tie"));
    tab.page.compose("tiế");
    tab.eventually(value, json!("tiế"));
    tab.page.insert_text("tiếng ");
    tab.eventually(value, json!("tiếng "));
    tab.page.compose("x");
    tab.eventually(value, json!("tiếng x"));
    tab.page.compose("");
    tab.eventually(value, json!("tiếng "));
    tab.page.insert_text("Việt");
    tab.eventually(value, json!("tiếng Việt"));

    // A select: the editor's menu by mouse and keys, arrows as usual.
    tab.click("select");
    let PageSignal::SelectOpened(menu) =
        tab.signal("menu", |s| matches!(s, PageSignal::SelectOpened(_)))
    else {
        unreachable!();
    };
    let labels: Vec<_> = menu
        .options
        .iter()
        .map(|o| (o.label.as_str(), o.disabled, o.group.as_deref()))
        .collect();
    assert_eq!(
        labels,
        [
            ("Alpha", false, None),
            ("Beta", true, Some("Greek")),
            ("Gamma", false, Some("Greek"))
        ]
    );
    assert_eq!(menu.selected, Some(0));
    assert_eq!(
        (menu.x, menu.y, menu.width, menu.height),
        (10., 90., 200., 30.)
    );
    tab.page.choose_option(Some(2));
    tab.message("chose g");
    tab.press("ArrowUp", None, Modifiers::default());
    tab.message("chose a");
    tab.press(" ", Some(" "), Modifiers::default());
    tab.signal("menu by key", |s| matches!(s, PageSignal::SelectOpened(_)));
    tab.page.choose_option(None);

    // Dialogs.
    tab.click("confirm");
    let PageSignal::Dialog(dialog) = tab.signal("dialog", |s| matches!(s, PageSignal::Dialog(_)))
    else {
        unreachable!();
    };
    assert_eq!(
        (dialog.kind, dialog.message.as_str(), dialog.url.as_str()),
        (DialogKind::Confirm, "sure?", address.as_str())
    );
    tab.page.answer_dialog(true, None);
    tab.message("answered true");

    // A file field.
    let first = temporary.path().join("one.txt");
    let second = temporary.path().join("two.txt");
    std::fs::write(&first, "1").expect("a file");
    std::fs::write(&second, "2").expect("a file");
    tab.click("file");
    let PageSignal::FileChooserOpened(chooser) = tab.signal("file chooser", |s| {
        matches!(s, PageSignal::FileChooserOpened(_))
    }) else {
        unreachable!();
    };
    assert!(chooser.multiple);
    tab.page.choose_files(chooser, vec![first, second]);
    tab.message("files one.txt,two.txt");

    // A window the page opens is not loaded, only named.
    tab.click("popup");
    let popup = format!("{address}/popup");
    tab.signal("popup", |s| {
        *s == PageSignal::WindowRequested(popup.clone())
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !requests
            .lock()
            .expect("requests")
            .iter()
            .any(|(path, _)| path == "/popup")
    );

    assert!(
        !tab.log
            .iter()
            .any(|s| matches!(s, PageSignal::WindowRequested(_))),
        "named once"
    );

    // So do the ways a person asks for a new tab.
    let at = tab.middle("popup");
    for (button, buttons, control) in [
        (MouseButton::Middle, 4, false),
        (MouseButton::Left, 1, true),
    ] {
        for (kind, buttons) in [(MouseKind::Down, buttons), (MouseKind::Up, 0)] {
            tab.page.mouse(MouseInput {
                kind,
                x: at.0,
                y: at.1,
                button,
                buttons,
                click_count: 1,
                modifiers: Modifiers {
                    control,
                    ..Modifiers::default()
                },
            });
        }
        tab.signal("new tab", |s| {
            *s == PageSignal::WindowRequested(popup.clone())
        });
    }

    // A download.
    tab.click("download");
    let PageSignal::DownloadStarted { id, suggested_name } = tab.signal("download", |s| {
        matches!(s, PageSignal::DownloadStarted { .. })
    }) else {
        unreachable!();
    };
    assert_eq!(suggested_name, "report.txt");
    let PageSignal::DownloadFinished { file, .. } = tab.signal("download end", |s| {
        matches!(s, PageSignal::DownloadFinished { .. })
    }) else {
        unreachable!();
    };
    let file = file.expect("saved");
    assert_eq!(file, downloads.join(&id));
    assert_eq!(
        std::fs::read_to_string(file).expect("readable"),
        "saved by the page"
    );

    // Pictures and paper.
    assert_eq!(
        png_size(&answer(tab.page.screenshot(Area::Visible))),
        (800, 600)
    );
    tab.page.wheel(WheelInput {
        x: 600.,
        y: 300.,
        delta_x: 0.,
        delta_y: 100.,
        modifiers: Modifiers::default(),
    });
    tab.eventually("scrollY", json!(100));
    let mark = Area::Rectangle {
        x: 10.,
        y: 190.,
        width: 50.,
        height: 30.,
    };
    assert_eq!(png_size(&answer(tab.page.screenshot(mark))), (50, 30));
    let content_width = tab.eval("document.documentElement.clientWidth");
    let whole = answer(tab.page.screenshot(Area::WholePage { max_height: 1000 }));
    assert_eq!(
        (json!(png_size(&whole).0), png_size(&whole).1),
        (content_width.clone(), 1000)
    );
    tab.eventually("document.documentElement.clientWidth", content_width);
    assert!(answer(tab.page.print_to_pdf()).starts_with(b"%PDF"));
    tab.settle();
    assert_eq!(
        tab.frame,
        Some((800, 600)),
        "frames keep their size after pictures"
    );

    // One picture pixel for each of the page's, however the screen draws it.
    let whole_is_the_pages_size = |tab: &mut Tab| {
        let width = tab.eval("document.documentElement.scrollWidth");
        let whole = answer(tab.page.screenshot(Area::WholePage { max_height: 1000 }));
        assert_eq!(
            (json!(png_size(&whole).0), png_size(&whole).1),
            (width, 1000)
        );
        tab.settle();
    };

    // Sharp at the screen's scale, and zoomed.
    tab.eval("scrollTo(0,0)");
    tab.page.resize(640, 480, 2., 1.);
    tab.frame_of((1280, 960));
    assert_eq!(
        tab.eval("[innerWidth, innerHeight, devicePixelRatio]"),
        json!([640, 480, 2])
    );
    tab.click("button");
    tab.message("clicked");
    assert_eq!(tab.eval("clickedAt"), json!([110, 25]));
    assert_eq!(
        png_size(&answer(tab.page.screenshot(Area::Visible))),
        (1280, 960)
    );
    whole_is_the_pages_size(&mut tab);
    tab.page.resize(800, 600, 1., 2.);
    tab.eventually("[innerWidth, innerHeight]", json!([400, 300]));
    tab.frame_of((800, 600));
    tab.click("button");
    tab.message("clicked");
    assert_eq!(tab.eval("clickedAt"), json!([110, 25]));
    whole_is_the_pages_size(&mut tab);
    tab.page.resize(1280, 800, 1., 1.);
    tab.frame_of((1280, 800));

    // Hidden, then shown again on a page that does not repaint.
    tab.settle();
    tab.page.set_visible(false);
    tab.settle();
    tab.frame = None;
    tab.page.set_visible(true);
    tab.frame_of((1280, 800));

    // On a still page, the first frame after a press is the one that shows it.
    let at = tab.middle("mark");
    tab.mouse(MouseKind::Move, at);
    let mut latencies = Vec::new();
    for _ in 0..20 {
        tab.settle();
        let before = tab.frames;
        let pressed = Instant::now();
        tab.mouse(MouseKind::Down, at);
        tab.until("frame after the press", |tab| {
            (tab.frames > before).then_some(())
        });
        latencies.push(pressed.elapsed());
        tab.mouse(MouseKind::Up, at);
    }
    latencies.sort();
    println!(
        "press to frame at 1280x800: median {:?}, worst {:?}",
        latencies[latencies.len() / 2],
        latencies.last().expect("some")
    );

    // Frames a second while the page animates.
    tab.eval(
        "(()=>{const s=document.getElementById('spin');let n=0;window.spinning=true;\
         const f=()=>{s.style.background=`hsl(${n++*7%360} 80% 50%)`;s.textContent=n;\
         if(spinning)requestAnimationFrame(f)};f()})()",
    );
    let warm = Instant::now();
    while warm.elapsed() < Duration::from_millis(300) {
        tab.read();
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = tab.frames;
    let counted = Instant::now();
    while counted.elapsed() < Duration::from_secs(2) {
        tab.read();
        std::thread::sleep(Duration::from_millis(1));
    }
    let rate = (tab.frames - before) as f64 / counted.elapsed().as_secs_f64();
    println!("animating at 1280x800: {rate:.1} frames a second");
    assert!(rate > 10., "{rate}");
    tab.eval("spinning=false");

    // Cookies.
    let session = Cookie {
        name: "session".into(),
        value: "one".into(),
        domain: "127.0.0.1".into(),
        path: "/".into(),
        http_only: true,
        ..Cookie::default()
    };
    let lasting = Cookie {
        name: "lasting".into(),
        value: "two".into(),
        domain: ".example.test".into(),
        path: "/".into(),
        secure: true,
        expires: Some(4_000_000_000),
        same_site: Some(SameSite::None),
        ..Cookie::default()
    };
    let refused = Cookie {
        name: "refused".into(),
        domain: "127.0.0.1".into(),
        same_site: Some(SameSite::None),
        ..Cookie::default()
    };
    assert_eq!(
        answer(
            tab.page
                .set_cookies(vec![session.clone(), lasting, refused])
        ),
        2
    );
    let mine = answer(tab.page.cookies(Some(&home)));
    assert_eq!(mine, vec![session]);
    let every = answer(tab.page.cookies(None));
    let kept = every.iter().find(|c| c.name == "lasting").expect("kept");
    assert_eq!(
        (kept.domain.as_str(), kept.same_site),
        (".example.test", Some(SameSite::None))
    );
    assert!(kept.expires.is_some());
    answer(tab.page.delete_cookie(&mine[0]));
    assert_eq!(answer(tab.page.cookies(Some(&home))), Vec::new());

    tab.eval("localStorage.setItem('k','v'); document.cookie='made=here'");
    answer(tab.page.clear_data());
    assert_eq!(tab.eval("localStorage.getItem('k')"), Value::Null);
    assert_eq!(answer(tab.page.cookies(None)), Vec::new());

    // History.
    tab.page.navigate(&format!("{address}/second"));
    tab.signal("second title", |s| *s == PageSignal::Title("Second".into()));
    tab.log.clear();
    tab.page.go_back();
    tab.signal("back", |s| *s == PageSignal::Url(home.clone()));
    tab.page.go_back();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(tab.eval("location.href"), json!(home));
    tab.page.go_forward();
    tab.eventually("document.title", json!("Second"));
    tab.page.reload(true);
    tab.signal("reload", |s| *s == PageSignal::LoadStarted);
    tab.signal("reloaded", |s| *s == PageSignal::LoadFinished);
    let thrown = wait(tab.page.evaluate("throw new Error('no')")).expect("answered");
    assert!(thrown.expect_err("a throw").to_string().contains("no"));

    // An extension.
    let extension = temporary.path().join("extension");
    std::fs::create_dir(&extension).expect("a folder");
    std::fs::write(
        extension.join("manifest.json"),
        r#"{"manifest_version":3,"name":"mark","version":"1",
            "content_scripts":[{"matches":["http://127.0.0.1/*"],"js":["mark.js"]}]}"#,
    )
    .expect("a file");
    std::fs::write(
        extension.join("mark.js"),
        "document.documentElement.dataset.marked='yes'",
    )
    .expect("a file");
    let loading = browser.clone();
    let folder = extension;
    let id = wait(async move { loading.load_extension(&folder).await }).expect("loaded");
    tab.page.reload(false);
    tab.eventually(
        "document.documentElement?.dataset.marked || ''",
        json!("yes"),
    );
    let removing = browser.clone();
    wait(async move { removing.remove_extension(&id).await }).expect("removed");

    // Closing the last page leaves the browser for the next one.
    tab.page.close();
    tab.until("end of signals", |tab| {
        matches!(tab.signals.try_recv(), Err(error) if error.is_closed()).then_some(())
    });
    let mut next = Tab::open(&browser, &home, &downloads);
    next.signal("title", |s| *s == PageSignal::Title("Home".into()));
    // A page that closes itself is gone.
    next.eventually("history.length", json!(1));
    next.eval("setTimeout(() => window.close(), 0)");
    next.signal("closed", |s| *s == PageSignal::Closed);

    drop(tab);
    drop(next);
    drop(browser);
    none_left(&data_directory);

    // The user agent is known now, so the browser is started only once.
    let again = Instant::now();
    let browser = start(launch(data_directory.clone()));
    println!("started again in {:?}", again.elapsed());
    drop(browser);
    none_left(&data_directory);
}

/// A browser and a tab on one of the test pages, kept until the test ends.
fn on(path: &str) -> (Browser, Tab, String, tempfile::TempDir) {
    let (address, _) = serve();
    let temporary = tempfile::tempdir().expect("a folder");
    let browser = start(launch(temporary.path().join("data")));
    let mut tab = Tab::open(&browser, &format!("{address}{path}"), temporary.path());
    tab.signal("load end", |s| *s == PageSignal::LoadFinished);
    (browser, tab, address, temporary)
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn what_a_page_posts_reaches_only_the_editor() {
    let (_browser, mut tab, address, _temporary) = on("/edit");
    tab.message("early loading");
    tab.eval(
        "(()=>{const real=String;window.stolen=[];\
         window.String=value=>{stolen.push(value);return real(value)};\
         ipc.postMessage('signed');window.String=real})()",
    );
    assert_eq!(tab.message("signed"), address);
    assert_eq!(tab.eval("stolen"), json!([]));

    tab.eval(
        "(()=>{ipc.postMessage('x'.repeat(256*1024+1));\
         const frame=document.createElement('iframe');document.body.append(frame);\
         frame.contentWindow.__zodeIpc?.('raw child');\
         frame.contentWindow.ipc?.postMessage('child');ipc.postMessage('after')})()",
    );
    tab.message("after");
    assert!(
        !tab.log
            .iter()
            .any(|s| matches!(s, PageSignal::Message { .. })),
        "more than was wanted"
    );
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn keys_neither_cut_into_nor_paste_from_the_browsers_clipboard() {
    let (_browser, mut tab, address, _temporary) = on("/edit");
    let control = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let value = "input.value";
    let pasted = "seen.filter(entry=>entry.startsWith('paste'))";
    let fill = |tab: &Tab, text: &str| {
        tab.eval(&format!(
            "(()=>{{input.value='{text}';input.focus();input.setSelectionRange(99,99);seen=[]}})()"
        ));
    };
    let pressed = |tab: &mut Tab, key: &str, modifiers: Modifiers| {
        tab.press(key, None, modifiers);
        tab.eventually(&format!("seen.includes('up {key}')"), json!(true));
    };

    // Something for the browser's own clipboard to hold.
    tab.eval("addEventListener('keydown',e=>{if(e.key==='q')document.execCommand('copy')})");
    fill(&tab, "stale");
    tab.eval("input.select()");
    pressed(&mut tab, "q", Modifiers::default());
    assert_eq!(tab.eval("seen.includes('copy')"), json!(true));
    // A key's own copy is not the editor's, which the page hears of instead.
    fill(&tab, "stale");
    tab.eval("input.select()");
    pressed(&mut tab, "c", control);
    assert_eq!(tab.eval("seen.includes('copy')"), json!(false));

    let both = Modifiers {
        shift: true,
        ..control
    };
    for (key, modifiers) in [("v", control), ("V", both), ("Insert", shift)] {
        fill(&tab, "a");
        pressed(&mut tab, key, modifiers);
        tab.page.paste("b");
        tab.eventually(value, json!("ab"));
        assert_eq!(tab.eval(pasted), json!(["paste b"]), "{key}");
        assert_eq!(
            tab.eval(&format!("seen.includes('down {key}')")),
            json!(true),
            "the page is not told of the key as it was"
        );
    }

    tab.eval("input.onpaste=event=>event.preventDefault()");
    fill(&tab, "a");
    pressed(&mut tab, "v", control);
    tab.page.paste("b");
    tab.eventually(pasted, json!(["paste b"]));
    assert_eq!(tab.eval(value), json!("a"));
    tab.eval("input.onpaste=null");

    fill(&tab, "keep");
    tab.eval("input.select()");
    pressed(&mut tab, "x", control);
    assert_eq!(
        tab.eval("[input.value, input.selectionStart, input.selectionEnd]"),
        json!(["keep", 0, 4])
    );

    // The frames below are tried with something to keep out again.
    fill(&tab, "stale");
    tab.eval("input.select()");
    pressed(&mut tab, "c", control);

    tab.eval("(()=>{rich.textContent='a';rich.focus();getSelection().selectAllChildren(rich);getSelection().collapseToEnd();seen=[]})()");
    pressed(&mut tab, "v", control);
    tab.page.paste("b");
    tab.eventually("rich.textContent", json!("ab"));

    tab.eval("(()=>{host.shadowRoot.firstChild.focus();seen=[]})()");
    tab.page.paste("s");
    tab.eventually("host.shadowRoot.firstChild.value", json!("s"));
    assert_eq!(tab.eval(pasted), json!(["paste s"]));

    // A frame a script wrote, and one of the same origin.
    tab.eval(
        "(()=>{const made=document.createElement('iframe');made.id='made';document.body.append(made);\
         made.contentDocument.write('<input>');made.contentDocument.close();\
         const same=document.createElement('iframe');same.id='same';same.src='/field';\
         document.body.append(same)})()",
    );
    tab.eventually(
        "same.contentDocument?.readyState==='complete'&&!!same.contentDocument.querySelector('input')",
        json!(true),
    );
    // Longer than the guard takes to reach a new frame.
    std::thread::sleep(Duration::from_millis(400));
    for frame in ["made", "same"] {
        let field = format!("{frame}.contentDocument.querySelector('input')");
        tab.eval(&format!("(()=>{{{frame}.focus();{field}.focus()}})()"));
        tab.press("v", None, control);
        tab.settle();
        tab.page.paste("f");
        tab.eventually(&format!("{field}.value"), json!("f"));
    }

    // A frame of another site runs apart from its page.
    let elsewhere = address.replace("127.0.0.1", "localhost");
    tab.eval(&format!(
        "(()=>{{const other=document.createElement('iframe');other.id='other';other.src='{elsewhere}/field';\
         other.style.cssText='position:fixed;left:500px;top:300px;width:200px;height:60px;border:0';\
         other.onload=()=>window.loaded=true;document.body.append(other);seen=[]}})()"
    ));
    tab.eventually("window.loaded===true", json!(true));
    // The frame of the same origin had the focus, and stays the active element
    // once it has left. Clicks reach a frame of another process once that has
    // been drawn.
    tab.until("focus in the other frame", |tab| {
        tab.settle();
        tab.click_at((600., 330.));
        tab.settle();
        (tab.eval("same.contentDocument.hasFocus()") == json!(false)).then_some(())
    });
    tab.page.paste("c");
    tab.eventually(
        "seen.filter(entry=>entry.startsWith('heard'))",
        json!(["heard c"]),
    );
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn an_extension_comes_out_with_no_page_open() {
    let temporary = tempfile::tempdir().expect("a folder");
    let folder = temporary.path().join("extension");
    std::fs::create_dir(&folder).expect("a folder");
    std::fs::write(
        folder.join("manifest.json"),
        r#"{"manifest_version":3,"name":"idle","version":"1"}"#,
    )
    .expect("a file");
    let browser = start(launch(temporary.path().join("data")));
    let loading = browser.clone();
    let id = wait(async move { loading.load_extension(&folder).await }).expect("loaded");
    wait(async move { browser.remove_extension(&id).await }).expect("removed");
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_page_around_a_hidden_frame_hears_nothing_pasted_into_it() {
    let (_browser, mut tab, _address, _temporary) = on("/hidden");
    std::thread::sleep(Duration::from_millis(500));
    for (number, (host, at)) in [("plain", 40.), ("delegates", 130.), ("editable", 220.)]
        .into_iter()
        .enumerate()
    {
        tab.eval("seen=[]");
        let text = format!("secret{number}");
        tab.until("focus in the hidden frame", |tab| {
            tab.settle();
            tab.click_at((50., at));
            tab.settle();
            (tab.eval("Object.getOwnPropertyDescriptor(Document.prototype,'activeElement').get.call(document).id")
                == json!(host))
            .then_some(())
        });
        tab.page.paste(&text);
        tab.eventually("seen", json!([format!("heard {text}")]));
    }
    // A field of the page's own inside a closed root is told, as any other.
    tab.eval("seen=[];deep.focus()");
    tab.page.paste("mine");
    tab.eventually("[seen,deep.value]", json!([["paste mine"], "mine"]));
    tab.eval("seen=[];named.focus()");
    tab.page.paste("by name");
    tab.eventually("seen", json!(["paste by name"]));
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn copy_and_cut_answer_what_the_focused_field_holds() {
    let (_browser, mut tab, address, _temporary) = on("/copy");
    let control = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    // As the editor does it: the key for the page, then the call.
    let take = |tab: &mut Tab, cut: bool| {
        tab.press(if cut { "x" } else { "c" }, None, control);
        answer(tab.page.copy(cut))
    };
    let choose = |tab: &Tab, field: &str, value: &str| {
        tab.eval(&format!(
            "(()=>{{{field}.focus();{field}.value='{value}';{field}.select();seen=[]}})()"
        ));
    };
    for (field, value) in [
        ("text", "plain text"),
        ("email", "a@example.test"),
        ("number", "12345"),
        ("area", "two words"),
    ] {
        choose(&tab, field, value);
        assert_eq!(take(&mut tab, false).as_deref(), Some(value), "{field}");
        assert_eq!(tab.eval("seen"), json!(["copy"]), "{field}");
        assert_eq!(take(&mut tab, true).as_deref(), Some(value), "{field}");
        tab.eventually(&format!("{field}.value"), json!(""));
        // Nothing is selected now.
        assert_eq!(take(&mut tab, true), None, "{field}");
    }

    choose(&tab, "secret", "hidden");
    assert_eq!(take(&mut tab, false), None);
    assert_eq!(take(&mut tab, true), None);
    assert_eq!(tab.eval("secret.value"), json!("hidden"));

    tab.eval("fixed.value='locked'");
    tab.eval("(()=>{fixed.focus();fixed.select()})()");
    assert_eq!(take(&mut tab, true).as_deref(), Some("locked"));
    assert_eq!(tab.eval("fixed.value"), json!("locked"));

    tab.eval("(()=>{rich.textContent='rich text';rich.focus();getSelection().selectAllChildren(rich)})()");
    assert_eq!(take(&mut tab, true).as_deref(), Some("rich text"));
    tab.eventually("rich.textContent", json!(""));

    tab.eval("(()=>{document.activeElement.blur();getSelection().selectAllChildren(words)})()");
    assert_eq!(take(&mut tab, true).as_deref(), Some("words of the page"));
    assert_eq!(tab.eval("words.textContent"), json!("words of the page"));

    // The page's own listener has the last word.
    choose(&tab, "theirs", "ignored");
    assert_eq!(take(&mut tab, false).as_deref(), Some("what the page says"));
    assert_eq!(take(&mut tab, true).as_deref(), Some("what the page cuts"));
    assert_eq!(tab.eval("theirs.value"), json!("ignored"));

    for (field, value) in [
        ("opened.shadowRoot.firstChild", "opened"),
        ("shutField", "inside"),
    ] {
        tab.eval(&format!("(()=>{{{field}.focus();{field}.select()}})()"));
        assert_eq!(take(&mut tab, true).as_deref(), Some(value), "{field}");
        tab.eventually(&format!("{field}.value"), json!(""));
    }

    // What is typed right after a cut comes after it.
    for _ in 0..5 {
        choose(&tab, "text", "replace me");
        tab.press("x", None, control);
        let cut = tab.page.copy(true);
        tab.type_text("ab");
        assert_eq!(answer(cut).as_deref(), Some("replace me"));
        tab.eventually("text.value", json!("ab"));
    }

    // A frame of another site.
    let elsewhere = address.replace("127.0.0.1", "localhost");
    tab.eval(&format!(
        "(()=>{{const other=document.createElement('iframe');other.id='other';other.src='{elsewhere}/field';\
         other.style.cssText='position:fixed;left:500px;top:300px;width:200px;height:60px;border:0';\
         addEventListener('message',e=>window.typed=e.data);other.onload=()=>window.framed=true;document.body.append(other)}})()"
    ));
    // Typed before its document is there, nothing arrives.
    tab.eventually("window.framed===true", json!(true));
    tab.until("focus in the other frame", |tab| {
        tab.settle();
        tab.click_at((600., 330.));
        tab.settle();
        (tab.eval("document.activeElement.id") == json!("other")).then_some(())
    });
    tab.type_text("framed");
    tab.eventually("window.typed", json!("framed"));
    tab.press("a", None, control);
    assert_eq!(take(&mut tab, true).as_deref(), Some("framed"));
    tab.eventually("window.typed", json!(""));
    // And its paste is its own.
    tab.press("v", None, control);
    tab.page.paste("pasted");
    tab.eventually("window.typed", json!("pasted"));
    // A frame that is busy does not hold up the others.
    tab.eval("other.remove()");
    tab.eval(&format!(
        "(()=>{{const busy=document.createElement('iframe');busy.src='{elsewhere}/busy';document.body.append(busy)}})()"
    ));
    std::thread::sleep(Duration::from_millis(1000));
    choose(&tab, "text", "");
    tab.page.paste("past the busy one");
    tab.eventually("text.value", json!("past the busy one"));
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn what_no_reader_could_hold_or_read_does_not_end_the_browser() {
    let (browser, tab, _address, _temporary) = on("/edit");
    tab.eval("console.log('x'.repeat(300*1024*1024));1");
    assert_eq!(tab.eval("1+1"), json!(2));
    assert!(browser.is_running());
    // Half a surrogate pair is a string to a page.
    assert_eq!(tab.eval("'a\\ud83dz'"), json!("a\u{fffd}z"));
}

/// The processes of the browser that uses `folder`.
fn browser_processes(folder: &Path, kind: &str) -> Vec<i32> {
    let folder = folder.to_string_lossy().into_owned();
    std::fs::read_dir("/proc")
        .expect("/proc")
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let id = entry.file_name().to_string_lossy().parse().ok()?;
            let line = std::fs::read(entry.path().join("cmdline")).ok()?;
            let line = String::from_utf8_lossy(&line);
            (line.contains(&folder) && line.contains(kind)).then_some(id)
        })
        .collect()
}

#[allow(clippy::disallowed_methods)]
fn signal_processes(signal: &str, processes: &[i32]) {
    for process in processes {
        std::process::Command::new("kill")
            .arg(signal)
            .arg(process.to_string())
            .status()
            .expect("signalled");
    }
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_browser_that_stops_answering_is_given_up_on() {
    let temporary = tempfile::tempdir().expect("a folder");
    let data_directory = temporary.path().join("data");
    let browser = start(launch(data_directory.clone()));
    signal_processes("-STOP", &browser_processes(&data_directory, ""));
    let asking = browser.clone();
    let options = PageOptions {
        url: "about:blank".into(),
        size: (800, 600),
        scale: 1.,
        user_agent: None,
        scripts: Vec::new(),
        downloads: temporary.path().to_path_buf(),
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let made = futures::executor::block_on(asking.new_page(options));
        sender.send(made.map(|_| ())).ok();
    });
    let made = receiver.recv_timeout(Duration::from_secs(30));
    signal_processes("-CONT", &browser_processes(&data_directory, ""));
    let error = made.expect("an answer").expect_err("no page");
    assert!(error.to_string().contains("did not answer"), "{error:#}");
    assert!(!browser.is_running());
    drop(browser);
    none_left(&data_directory);
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn clearing_data_takes_everything_the_profile_kept() {
    let (address, _) = serve();
    // A second port of the same host, never visited again before clearing.
    let (other_port, _) = serve();
    let temporary = tempfile::tempdir().expect("a folder");
    let data_directory = temporary.path().join("data");
    let elsewhere = address.replace("127.0.0.1", "localhost");
    let open = |browser: &Browser, url: String| {
        let mut tab = Tab::open(browser, &url, temporary.path());
        tab.signal("load end", |s| *s == PageSignal::LoadFinished);
        tab
    };
    let keep = |tab: &mut Tab| {
        tab.eval("keep()");
        tab.eventually("window.kept===true", json!(true));
    };
    let framed = |tab: &mut Tab, query: &str| {
        tab.eval(&format!(
            "(()=>{{window.framed=undefined;const f=document.createElement('iframe');\
             f.src='{elsewhere}/store{query}';document.body.append(f)}})()"
        ));
        tab.eventually("window.framed!==undefined", json!(true));
        tab.eval("window.framed")
    };

    let browser = start(launch(data_directory.clone()));
    let mut tab = open(&browser, format!("{address}/store"));
    keep(&mut tab);
    framed(&mut tab, "?frame-keep");
    let mut second = open(&browser, format!("{other_port}/store"));
    keep(&mut second);
    drop((tab, second, browser));
    none_left(&data_directory);

    let browser = start(launch(data_directory));
    let mut tab = open(&browser, format!("{address}/edit"));
    answer(tab.page.clear_data());
    for site in [&address, &other_port] {
        tab.page.navigate(&format!("{site}/store"));
        tab.eventually(
            "location.href.endsWith('/store')&&typeof read",
            json!("function"),
        );
        tab.eval("read()");
        tab.eventually("window.found", json!([null, "", 0, 0]));
    }
    tab.page.navigate(&format!("{address}/store"));
    tab.eventually(
        "location.href.startsWith('http://127.0.0.1')&&typeof read",
        json!("function"),
    );
    assert_eq!(framed(&mut tab, "?frame"), Value::Null);
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn only_a_press_opens_a_tab_and_only_one() {
    let (_browser, mut tab, _address, _temporary) = on("/popups");
    let asked = |tab: &mut Tab| {
        std::thread::sleep(Duration::from_millis(500));
        tab.read();
        let asked: Vec<PageSignal> = tab
            .log
            .iter()
            .filter(|s| matches!(s, PageSignal::WindowRequested(_)))
            .cloned()
            .collect();
        tab.log.clear();
        asked.len()
    };
    tab.eval("forge()");
    assert_eq!(asked(&mut tab), 0, "a script's own clicks");
    tab.click("many");
    assert_eq!(asked(&mut tab), 1, "one press");
    let at = tab.middle("link");
    for (kind, buttons) in [(MouseKind::Down, 4), (MouseKind::Up, 0)] {
        tab.page.mouse(MouseInput {
            kind,
            x: at.0,
            y: at.1,
            button: MouseButton::Middle,
            buttons,
            click_count: 1,
            modifiers: Modifiers::default(),
        });
    }
    assert_eq!(asked(&mut tab), 1, "a middle press on a link");
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn downloads_without_a_press_are_bounded_and_a_closed_tabs_are_dropped() {
    let (_browser, mut tab, _address, temporary) = on("/saves");
    let started = |tab: &mut Tab, count: usize| {
        tab.log.clear();
        tab.eval(&format!("(()=>{{window.saved=false;save({count})}})()"));
        tab.eventually("window.saved", json!(true));
        std::thread::sleep(Duration::from_millis(500));
        tab.read();
        tab.log
            .iter()
            .filter(|s| matches!(s, PageSignal::DownloadStarted { .. }))
            .count()
    };
    assert_eq!(started(&mut tab, 25), 10, "with no press");
    tab.click("again");
    assert_eq!(started(&mut tab, 3), 3, "after a press");

    tab.log.clear();
    tab.click("slow");
    let PageSignal::DownloadStarted { id, .. } = tab.signal("the slow one", |s| {
        matches!(s, PageSignal::DownloadStarted { .. })
    }) else {
        unreachable!();
    };
    let partial = temporary.path().join(&id);
    let left = || {
        std::fs::read_dir(temporary.path())
            .expect("the folder")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&id))
            .count()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while left() == 0 {
        assert!(
            Instant::now() < deadline,
            "nothing at {}",
            partial.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    tab.page.close();
    while left() > 0 {
        assert!(Instant::now() < deadline, "the download goes on");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_crashed_page_is_not_one_that_closed_itself() {
    let (browser, mut tab, _address, temporary) = on("/edit");
    signal_processes(
        "-KILL",
        &browser_processes(&temporary.path().join("data"), "--type=renderer"),
    );
    let end = tab.signal("end", |s| {
        matches!(s, PageSignal::Gone | PageSignal::Closed)
    });
    assert_eq!(end, PageSignal::Gone);
    assert!(browser.is_running());
}

const CONTROL: Modifiers = Modifiers {
    alt: false,
    control: true,
    meta: false,
    shift: false,
};

/// Puts `value` in the page's `input`, selected.
fn choose_all(tab: &Tab, value: &str) {
    tab.eval(&format!(
        "(()=>{{input.value='{value}';input.focus();input.select();seen=[]}})()"
    ));
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn closed_roots_deeper_than_are_looked_into_are_handed_nothing() {
    let (_browser, mut tab, address, _temporary) = on("/deep");
    let focused =
        "Object.getOwnPropertyDescriptor(Document.prototype,'activeElement').get.call(document).id";
    let click = |tab: &mut Tab| {
        tab.until("focus at the bottom", |tab| {
            tab.settle();
            tab.click_at((50., 30.));
            tab.settle();
            (tab.eval(focused) == json!("outer")).then_some(())
        });
    };
    std::thread::sleep(Duration::from_millis(300));
    click(&mut tab);
    tab.page.paste("nobody's");
    tab.type_text("z");
    tab.eventually("[seen,bottom.value]", json!([[], "z"]));

    // A frame there takes its own text, and the page around it hears none.
    let (other_port, _) = serve();
    let elsewhere = address.replace("127.0.0.1", "localhost");
    for (round, at) in [
        &other_port,
        &other_port,
        &other_port,
        &other_port,
        &elsewhere,
    ]
    .into_iter()
    .enumerate()
    {
        tab.page
            .navigate(&format!("{address}/deep?at={at}&round={round}"));
        tab.signal("load end", |s| *s == PageSignal::LoadFinished);
        tab.eventually(
            &format!("location.search.endsWith('round={round}')"),
            json!(true),
        );
        std::thread::sleep(Duration::from_millis(300));
        click(&mut tab);
        let text = format!("secret{round}");
        tab.page.paste(&text);
        tab.eventually("seen", json!([format!("heard {text}")]));
    }
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_key_the_page_took_for_itself_cuts_copies_and_pastes_nothing() {
    let (_browser, mut tab, address, _temporary) = on("/edit");
    tab.eval("addEventListener('keydown',e=>{if(e.ctrlKey&&window.taking)e.preventDefault()});window.taking=true");
    let clipboard = "seen.filter(entry=>/^(cut|copy|paste)/.test(entry))";

    choose_all(&tab, "keep me");
    tab.press("x", None, CONTROL);
    assert_eq!(answer(tab.page.copy(true)), None);
    tab.press("c", None, CONTROL);
    assert_eq!(answer(tab.page.copy(false)), None);
    tab.press("v", None, CONTROL);
    tab.page.paste("not this");
    // As from a menu, with no key before it, right after one that was taken.
    assert_eq!(tab.eval("input.value"), json!("keep me"));
    assert_eq!(tab.eval(clipboard), json!([]));
    assert_eq!(answer(tab.page.copy(false)).as_deref(), Some("keep me"));
    tab.page.paste("from a menu");
    tab.eventually("input.value", json!("from a menu"));

    tab.eval("window.taking=false");
    choose_all(&tab, "keep me");
    tab.press("x", None, CONTROL);
    assert_eq!(answer(tab.page.copy(true)).as_deref(), Some("keep me"));

    // A frame of another site that takes its keys for itself.
    let elsewhere = address.replace("127.0.0.1", "localhost");
    tab.eval(&format!(
        "(()=>{{const other=document.createElement('iframe');other.id='other';\
         other.src='{elsewhere}/field?taking';other.style.cssText='position:fixed;left:500px;top:300px;width:200px;height:60px;border:0';\
         addEventListener('message',e=>window.typed=e.data);other.onload=()=>window.framed=true;document.body.append(other)}})()"
    ));
    // Typed before its document is there, nothing arrives.
    tab.eventually("window.framed===true", json!(true));
    tab.until("focus in the other frame", |tab| {
        tab.settle();
        tab.click_at((600., 330.));
        tab.settle();
        (tab.eval("document.activeElement.id") == json!("other")).then_some(())
    });
    tab.type_text("in");
    tab.eventually("window.typed", json!("in"));
    tab.press("v", None, CONTROL);
    tab.page.paste("not this");
    tab.press("x", None, CONTROL);
    assert_eq!(answer(tab.page.copy(true)), None);
    tab.type_text("!");
    tab.eventually("window.typed", json!("in!"));
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_paste_right_after_a_cut_takes_what_was_cut() {
    let (_browser, mut tab, _address, _temporary) = on("/edit");
    for _ in 0..3 {
        choose_all(&tab, "moved me");
        tab.press("x", None, CONTROL);
        let cut = tab.page.copy(true);
        tab.press("v", None, CONTROL);
        tab.page.paste("stale");
        tab.press("v", None, CONTROL);
        tab.page.paste("stale");
        tab.type_text("!");
        assert_eq!(answer(cut).as_deref(), Some("moved me"));
        // Both came while the cut had not answered.
        tab.eventually("input.value", json!("moved memoved me!"));
    }
    // A copy that finds nothing leaves what was to be pasted.
    choose_all(&tab, "");
    tab.press("c", None, CONTROL);
    let copy = tab.page.copy(false);
    tab.press("v", None, CONTROL);
    tab.page.paste("given");
    assert_eq!(answer(copy), None);
    tab.eventually("input.value", json!("given"));
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn busy_frames_do_not_hold_up_a_paste_or_a_cut() {
    let (_browser, mut tab, address, _temporary) = on("/edit");
    let elsewhere = address.replace("127.0.0.1", "localhost");
    tab.eval(&format!(
        "for(let i=0;i<6;i++){{const busy=document.createElement('iframe');busy.src='{elsewhere}/busy';document.body.append(busy)}}"
    ));
    std::thread::sleep(Duration::from_millis(1500));
    choose_all(&tab, "old");
    let started = Instant::now();
    tab.page.paste("past them");
    tab.eventually("input.value", json!("past them"));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    tab.eval("input.select()");
    let started = Instant::now();
    assert_eq!(answer(tab.page.copy(true)).as_deref(), Some("past them"));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_cut_that_cannot_be_given_takes_nothing_away() {
    let (_browser, mut tab, _address, _temporary) = on("/copy");
    let refused = |tab: &mut Tab| {
        tab.press("x", None, CONTROL);
        wait(tab.page.copy(true))
            .expect("answered")
            .expect_err("refused")
            .to_string()
    };
    tab.eval(
        "(()=>{area.value=('y'.repeat(999)+'\\n').repeat(17*1024);area.focus();area.select()})()",
    );
    // Laying out that much takes a while, which is not the cut's.
    tab.eval("requestAnimationFrame(()=>setTimeout(()=>window.drawn=true))");
    tab.eventually("window.drawn===true", json!(true));
    let error = refused(&mut tab);
    assert!(error.contains("Too much"), "{error}");
    assert_eq!(tab.eval("area.value.length"), json!(17 * 1024 * 1000));
    tab.eval("area.value=''");

    tab.eval("text.addEventListener('cut',()=>{const end=Date.now()+2500;while(Date.now()<end){}},{once:true})");
    tab.eval("(()=>{text.value='slow';text.focus();text.select()})()");
    let error = refused(&mut tab);
    assert!(error.contains("slow to cut"), "{error}");
    assert_eq!(tab.eval("text.value"), json!("slow"));

    // One that cuts by itself has taken the text away by then: it is handed over.
    tab.eval(
        "text.addEventListener('cut',e=>{e.clipboardData.setData('text/plain',text.value);e.preventDefault();\
         text.value='';const end=Date.now()+2500;while(Date.now()<end){}},{once:true})",
    );
    tab.eval("(()=>{text.value='its own';text.focus();text.select()})()");
    tab.press("x", None, CONTROL);
    assert_eq!(answer(tab.page.copy(true)).as_deref(), Some("its own"));
    assert_eq!(tab.eval("text.value"), json!(""));
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_page_that_loads_itself_again_gets_no_more_downloads() {
    let (_browser, mut tab, _address, _temporary) = on("/again");
    tab.until("its second round", |tab| {
        std::thread::sleep(Duration::from_millis(50));
        let done = wait(tab.page.evaluate("window.done===true")).expect("answered");
        done.is_ok_and(|done| done == true).then_some(())
    });
    tab.settle();
    let started = tab
        .log
        .iter()
        .filter(|s| matches!(s, PageSignal::DownloadStarted { .. }))
        .count();
    assert_eq!(started, 10);
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_download_outlives_the_page_that_closed_itself() {
    let (browser, mut tab, address, temporary) = on("/leaving");
    tab.click("go");
    let end = tab.signal("the page's end", |s| {
        matches!(s, PageSignal::Closed | PageSignal::Gone)
    });
    assert_eq!(end, PageSignal::Closed);
    let at = |wanted: fn(&PageSignal) -> bool| tab.log.iter().position(wanted);
    let told = at(|s| *s == PageSignal::Closing);
    let saved = at(|s| matches!(s, PageSignal::DownloadFinished { .. }));
    assert!(
        told.is_some() && told < saved,
        "told at once: {:?}",
        tab.log
    );
    let file = tab.log.iter().find_map(|s| match s {
        PageSignal::DownloadFinished { file, .. } => file.clone(),
        _ => None,
    });
    let file = file.unwrap_or_else(|| panic!("finished before it closed: {:?}", tab.log));
    assert_eq!(std::fs::metadata(&file).expect("kept").len(), 409_600);

    // Closed by the editor meanwhile, what it was saving goes with it.
    let folder = temporary.path().join("second");
    std::fs::create_dir(&folder).expect("a folder");
    let mut tab = Tab::open(&browser, &format!("{address}/leaving?for-good"), &folder);
    tab.signal("load end", |s| *s == PageSignal::LoadFinished);
    tab.click("go");
    tab.signal("start", |s| matches!(s, PageSignal::DownloadStarted { .. }));
    std::thread::sleep(Duration::from_millis(800));
    tab.read();
    assert!(!tab.log.contains(&PageSignal::Closed), "it is still saving");
    tab.page.close();
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::read_dir(&folder).expect("the folder").count() > 0 {
        assert!(Instant::now() < deadline, "the download goes on");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Clicked until the frame is drawn where the clicks can find it, and runs: a
/// window it opened holds it until that is closed, and input meanwhile is lost.
fn frame_takes_clicks(tab: &mut Tab) {
    tab.log.clear();
    tab.until("the frame", |tab| {
        tab.click_at((50., 320.));
        std::thread::sleep(Duration::from_millis(200));
        tab.read();
        tab.log
            .iter()
            .any(|s| matches!(s, PageSignal::Message { text, .. } if text == "hit"))
            .then_some(())
    });
}

/// A tab with a frame of another site, and that frame's origin.
fn asking() -> (Browser, Tab, String, tempfile::TempDir) {
    let (browser, mut tab, address, temporary) = on("/asking");
    frame_takes_clicks(&mut tab);
    let elsewhere = address.replace("127.0.0.1", "localhost");
    (browser, tab, elsewhere, temporary)
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_frame_of_another_sites_dialogs_are_asked_in_its_tab() {
    let (_browser, mut tab, elsewhere, _temporary) = asking();
    let asked = |tab: &mut Tab, button: f64, wanted: (DialogKind, &str)| {
        tab.click_at((50., button));
        let PageSignal::Dialog(dialog) =
            tab.signal(wanted.1, |s| matches!(s, PageSignal::Dialog(_)))
        else {
            unreachable!();
        };
        assert_eq!((dialog.kind, dialog.message.as_str()), wanted);
        assert_eq!(dialog.url, elsewhere);
    };
    asked(&mut tab, 20., (DialogKind::Alert, "from a frame"));
    tab.page.answer_dialog(true, None);
    tab.message("alerted");
    asked(&mut tab, 70., (DialogKind::Confirm, "sure?"));
    tab.page.answer_dialog(false, None);
    tab.message("confirmed false");
    asked(&mut tab, 120., (DialogKind::Prompt, "name?"));
    tab.page.answer_dialog(true, Some("you"));
    tab.message("prompted you");
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_file_field_in_a_frame_of_another_site_is_given_its_files() {
    let (_browser, mut tab, _elsewhere, temporary) = asking();
    let file = temporary.path().join("framed.txt");
    std::fs::write(&file, "1").expect("a file");
    tab.click_at((50., 170.));
    let PageSignal::FileChooserOpened(chooser) = tab.signal("file chooser", |s| {
        matches!(s, PageSignal::FileChooserOpened(_))
    }) else {
        unreachable!();
    };
    assert!(!chooser.multiple);
    tab.page.choose_files(chooser, vec![file]);
    tab.message("files framed.txt");
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_frame_of_another_sites_windows_are_named_to_its_tab() {
    let (_browser, mut tab, elsewhere, _temporary) = asking();
    let named = |tab: &mut Tab, path: &str| {
        let wanted = PageSignal::WindowRequested(format!("{elsewhere}{path}"));
        tab.signal(path, |s| *s == wanted);
    };
    tab.click_at((50., 220.));
    named(&mut tab, "/second?framed");
    frame_takes_clicks(&mut tab);
    let at = (50., 270.);
    for (kind, buttons) in [(MouseKind::Down, 1), (MouseKind::Up, 0)] {
        tab.page.mouse(MouseInput {
            kind,
            x: at.0,
            y: at.1,
            button: MouseButton::Left,
            buttons,
            click_count: 1,
            modifiers: CONTROL,
        });
    }
    named(&mut tab, "/second?linked");
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_frame_of_another_site_saves_for_its_own_page() {
    let (browser, mut shown, address, temporary) = on("/edit");
    let mut behind = Tab::open(&browser, &format!("{address}/edit"), temporary.path());
    behind.signal("load end", |s| *s == PageSignal::LoadFinished);
    behind.page.set_visible(false);
    let elsewhere = address.replace("127.0.0.1", "localhost");
    for path in ["saver", "saver?inside"] {
        behind.eval(&format!(
            "(()=>{{const f=document.createElement('iframe');f.src='{elsewhere}/{path}';document.body.append(f)}})()"
        ));
        behind.signal(path, |s| matches!(s, PageSignal::DownloadStarted { .. }));
    }
    shown.read();
    assert!(
        !shown
            .log
            .iter()
            .any(|s| matches!(s, PageSignal::DownloadStarted { .. })),
        "another tab's download"
    );
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_new_document_starts_with_no_press_and_nothing_saved() {
    let (_browser, mut tab, address, _temporary) = on("/saves");
    let started = |tab: &mut Tab, count: usize| {
        tab.log.clear();
        tab.eval(&format!("(()=>{{window.saved=false;save({count})}})()"));
        tab.eventually("window.saved", json!(true));
        std::thread::sleep(Duration::from_millis(500));
        tab.read();
        tab.log
            .iter()
            .filter(|s| matches!(s, PageSignal::DownloadStarted { .. }))
            .count()
    };
    assert_eq!(started(&mut tab, 12), 10);
    let load = |tab: &mut Tab, path: &str| {
        tab.log.clear();
        tab.page.navigate(&format!("{address}/{path}"));
        tab.signal("load end", |s| *s == PageSignal::LoadFinished);
        tab.eventually(&format!("location.href.endsWith('{path}')"), json!(true));
    };
    load(&mut tab, "saves?again");
    assert_eq!(started(&mut tab, 3), 3);

    load(&mut tab, "popups");
    tab.click_at((400., 400.));
    load(&mut tab, "popups?next");
    tab.log.clear();
    tab.eval("forge()");
    std::thread::sleep(Duration::from_millis(500));
    tab.read();
    assert!(
        !tab.log
            .iter()
            .any(|s| matches!(s, PageSignal::WindowRequested(_))),
        "a press on the page before"
    );
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_browser_ended_from_outside_takes_no_page_for_closed() {
    // The browser alone, as a task manager ends it, and every process of it,
    // as `pkill` does.
    for kind in ["main", "all"] {
        for round in 0..3 {
            let (_browser, mut tab, address, temporary) = on("/edit");
            let data = temporary.path().join("data");
            let _others: Vec<Tab> = (0..3)
                .map(|_| Tab::open(&_browser, &format!("{address}/second"), temporary.path()))
                .collect();
            let mut processes = browser_processes(&data, "");
            if kind == "main" {
                let others = browser_processes(&data, "--type=");
                processes.retain(|process| !others.contains(process));
            }
            signal_processes("-TERM", &processes);
            let end = tab.signal("end", |s| {
                matches!(s, PageSignal::Gone | PageSignal::Closed)
            });
            assert_eq!(end, PageSignal::Gone, "{kind} {round}");
        }
    }
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_page_that_opens_a_window_goes_on_working() {
    opens_windows_and_goes_on(Vec::new());
    // Where windows that cannot reach each other share a process all the same.
    opens_windows_and_goes_on(vec!["--renderer-process-limit=1".into()]);
}

fn opens_windows_and_goes_on(extra_arguments: Vec<String>) {
    let (address, requests) = serve();
    let temporary = tempfile::tempdir().expect("a folder");
    let shared = !extra_arguments.is_empty();
    let browser = start(Launch {
        extra_arguments,
        ..launch(temporary.path().join("data"))
    });
    let opener = format!("{address}/opener");
    let open = || {
        let mut tab = Tab::open(&browser, &opener, temporary.path());
        tab.signal("load end", |s| *s == PageSignal::LoadFinished);
        tab
    };
    let goes_on = |tab: &mut Tab, after: &str| {
        // Time for the window to be made, and closed.
        std::thread::sleep(Duration::from_millis(500));
        let (sender, answered) = std::sync::mpsc::channel();
        let asked = tab.page.evaluate("[1+1,ran]");
        std::thread::spawn(move || {
            sender.send(futures::executor::block_on(asked)).ok();
        });
        let value = answered
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("frozen after {after}"));
        assert_eq!(
            value.expect("answered").expect("value"),
            json!([2, 0]),
            "{after}"
        );
        tab.click("count");
        tab.eventually("clicks", json!(1));
        tab.log.clear();
        tab.page.reload(false);
        tab.signal(&format!("reload after {after}"), |s| {
            *s == PageSignal::LoadFinished
        });
        tab.eventually("clicks", json!(0));
    };
    let asked_for = |tab: &mut Tab, path: &str| {
        let address = format!("{address}{path}");
        tab.signal(path, |s| *s == PageSignal::WindowRequested(address.clone()));
    };

    let mut tab = open();
    tab.click("go");
    asked_for(&mut tab, "/popped?button");
    goes_on(&mut tab, "window.open");

    tab.eval("what='about:blank'");
    tab.click("go");
    goes_on(&mut tab, "window.open of a blank page");

    tab.eval("window.open('/popped?unasked');1");
    goes_on(&mut tab, "a window nobody pressed for");

    tab.click("link");
    asked_for(&mut tab, "/popped?link");
    goes_on(&mut tab, "a link for a new tab");

    tab.click("apart");
    asked_for(&mut tab, "/popped?apart");
    goes_on(&mut tab, "window.open with noopener");

    tab.click("owned");
    asked_for(&mut tab, "/popped?owned");
    goes_on(&mut tab, "a link that keeps its opener");

    let at = tab.middle("held");
    for (kind, buttons) in [(MouseKind::Down, 1), (MouseKind::Up, 0)] {
        tab.page.mouse(MouseInput {
            kind,
            x: at.0,
            y: at.1,
            button: MouseButton::Left,
            buttons,
            click_count: 1,
            modifiers: CONTROL,
        });
    }
    asked_for(&mut tab, "/popped?ctrl");
    goes_on(&mut tab, "a ctrl+click");

    // From a frame of another site.
    let elsewhere = address.replace("127.0.0.1", "localhost");
    tab.eval(&format!(
        "(()=>{{const f=document.createElement('iframe');f.src='{elsewhere}/opener';\
         f.style.cssText='position:fixed;left:300px;top:0;width:200px;height:200px;border:0';document.body.append(f)}})()"
    ));
    // Clicked until the frame is drawn where the clicks can find it.
    tab.until("the frame's window.open", |tab| {
        std::thread::sleep(Duration::from_millis(300));
        tab.click_at((350., 20.));
        std::thread::sleep(Duration::from_millis(300));
        tab.click_at((350., 70.));
        std::thread::sleep(Duration::from_millis(100));
        (!tab.eval("window.heard??null").is_null()).then_some(())
    });
    // The press that drew its answer may not have been the one for the window.
    tab.log.clear();
    tab.click_at((350., 20.));
    let framed = format!("{elsewhere}/popped?button");
    tab.signal("the frame's window", |s| {
        *s == PageSignal::WindowRequested(framed.clone())
    });
    goes_on(&mut tab, "a frame's window.open");

    let mut leaving = open();
    leaving.click("leave");
    leaving.signal("its end", |s| *s == PageSignal::Closed);
    goes_on(&mut tab, "a page that opened one and left");

    let requested = requests.lock().expect("requests");
    let ran: Vec<&String> = requested
        .iter()
        .map(|(path, _)| path)
        .filter(|path| path.starts_with("/popped-ran"))
        .collect();
    assert!(
        ran.is_empty(),
        "shared processes {shared}: a window ran its scripts: {ran:?}"
    );
    for popped in [
        "/popped?button",
        "/popped?owned",
        "/popped?leaving",
        "/popped?apart",
    ] {
        assert!(
            !requested.iter().any(|(path, _)| path == popped),
            "{popped} was asked for"
        );
    }
}

/// Run by `a_killed_editor_takes_its_browser_along` in a process of its own.
#[test]
#[ignore = "a helper of another test"]
fn hold_a_browser_open() {
    let Some(data_directory) = std::env::var_os("ZODE_TEST_HOLD") else {
        return;
    };
    let _browser = start(launch(data_directory.into()));
    println!("holding");
    std::thread::sleep(Duration::from_secs(30));
}

#[test]
#[ignore = "needs a browser in ZODE_TEST_CHROMIUM"]
fn a_killed_editor_takes_its_browser_along() {
    let temporary = tempfile::tempdir().expect("a folder");
    let data_directory = temporary.path().join("held");
    let mut editor = smol_free_child(&data_directory);
    let mut output = BufReader::new(editor.stdout.take().expect("piped"));
    let mut line = String::new();
    while !line.contains("holding") {
        line.clear();
        assert!(
            output.read_line(&mut line).expect("readable") > 0,
            "it ended early"
        );
    }
    assert!(processes_using(&data_directory) > 0);
    editor.kill().expect("killed");
    editor.wait().expect("reaped");
    none_left(&data_directory);
    let mut rest = Vec::new();
    output.read_to_end(&mut rest).ok();
}

#[allow(clippy::disallowed_methods)]
fn smol_free_child(data_directory: &Path) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().expect("this test"))
        .args(["--ignored", "--exact", "hold_a_browser_open", "--nocapture"])
        .env("ZODE_TEST_HOLD", data_directory)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("started")
}
