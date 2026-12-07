import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import { controlledClock, hookHost, loadTs } from "./helpers/frontend-test-runtime.mjs";

test("slot selection uses actual width, capped DPR, source clamp and both aspect ratios", () => {
  const { selectArtworkVariant } = loadTs("lib/use-artwork-slot.ts", { react: {}, "./artwork-image": {} });
  const album = { variants: [192,320,384,640].map(width => ({ width, height: width, url: `${width}` })) };
  const playlist = { variants: [384,512,768,960].map(width => ({ width, height: Math.round(width*243/512), url: `${width}` })) };
  assert.equal(selectArtworkVariant(album,178,1).width,192);
  assert.equal(selectArtworkVariant(album,178,2).width,384);
  assert.equal(selectArtworkVariant(album,178,4).width,384);
  assert.equal(selectArtworkVariant(album,160,1).width,192);
  assert.equal(selectArtworkVariant(album,160,2).width,320);
  assert.equal(selectArtworkVariant(playlist,470,2).width,960);
  assert.equal(selectArtworkVariant(playlist,356,2).width,768);
  assert.equal(selectArtworkVariant(playlist,254,2).width,512);
  assert.equal(selectArtworkVariant({ variants: [{ width: 300 }] },470,2).width,300);
});

test("track listing cover container establishes positioning context for adaptive and search artwork", () => {
  const searchCss = fs.readFileSync(new URL("../src/frontend/app/styles/search.css", import.meta.url), "utf8");
  const artBlock = searchCss.match(/\.search-art\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(artBlock, /position:\s*relative\s*;/);
  assert.match(searchCss, /\.search-art\s*>\s*img\s*\{[^}]*position:\s*absolute[^}]*inset:\s*0/);
});

function imageEnvironment(clock) {
  const images = [], listeners = new Map(), document = { hidden: false,
    addEventListener: (event, callback) => listeners.set(event,callback),
    removeEventListener: event => listeners.delete(event) };
  class Image { set src(value) { this.url = value; } }
  const factory = class extends Image { constructor() { super(); images.push(this); } };
  const dependencies = { "./application-activity": { observeActivity: callback => {
    listeners.set("activity",callback); callback({ active: true }); return () => listeners.delete("activity");
  } } };
  return { images, listeners, document, dependencies, globals: { ...clock.globals, document, Image: factory } };
}

test("image load retries finite bursts, pauses hidden work, disposes callbacks and rejects stale load", async () => {
  const clock = controlledClock(), env = imageEnvironment(clock), loaded = [], failed = [];
  const { loadArtworkImage } = loadTs("lib/artwork-image.ts",env.dependencies,env.globals);
  const stop = loadArtworkImage("local://cover", url => loaded.push(url), () => failed.push(true));
  const stale = env.images[0].onload;
  env.images[0].onerror(); assert.equal(clock.count(),1);
  env.document.hidden = true; env.listeners.get("activity")({ active: !env.document.hidden }); assert.equal(clock.count(),0);
  await clock.advance(1000); assert.equal(env.images.length,1);
  env.document.hidden = false; env.listeners.get("activity")({ active: !env.document.hidden }); assert.equal(env.images.length,2);
  env.images[1].onerror(); await clock.advance(400); assert.equal(env.images.length,3);
  env.images[2].onload(); assert.deepEqual(loaded,["local://cover"]); assert.equal(clock.count(),0);
  stop(); stale(); assert.deepEqual(loaded,["local://cover"]); assert.equal(env.listeners.size,0); assert.equal(failed.length,0);
  const suspend = loadArtworkImage("local://suspend", url => loaded.push(url), () => failed.push(true));
  const beforeSuspend = env.images.length;
  const suspendedLoad = env.images.at(-1).onload, suspendedError = env.images.at(-1).onerror;
  suspendedError(); assert.equal(clock.count(),1);
  assert.equal(env.document.hidden,false,"OS suspension can happen while the document remains visible");
  env.listeners.get("activity")({ active: false, cycle: 1 }); assert.equal(clock.count(),0);
  suspendedLoad(); suspendedError(); assert.equal(clock.count(),0); assert.deepEqual(loaded,["local://cover"]);
  await clock.advance(5000); assert.equal(env.images.length,beforeSuspend);
  env.listeners.get("activity")({ active: true, cycle: 1 }); assert.equal(env.images.length,beforeSuspend+1);
  const resumed = env.images.at(-1);
  suspendedLoad(); suspendedError(); assert.equal(clock.count(),0); assert.deepEqual(loaded,["local://cover"]);
  assert.ok(resumed.onload,"stale completion cannot dispose the resumed candidate");
  env.listeners.get("activity")({ active: true, cycle: 1 }); assert.equal(env.images.length,beforeSuspend+1,"awake duplicate starts no extra request");
  suspend();
  const dispose = loadArtworkImage("local://failure",()=>{},()=>failed.push(true));
  for (const delay of [120,400,1200]) { env.images.at(-1).onerror(); await clock.advance(delay); }
  env.images.at(-1).onerror(); assert.equal(failed.length,1); assert.equal(clock.count(),0); dispose();
});

test("slot observes width and density, retains same-owner replacement, invalidates account/item ownership", () => {
  const host = hookHost(), requests = [], callbacks = new Map(); let resize;
  const node = { clientWidth: 178 }, ref = { current: node };
  const window = { devicePixelRatio: 1, addEventListener() {},removeEventListener() {},
    matchMedia: () => ({ addEventListener: (_,callback) => callbacks.set("density",callback),removeEventListener() {} }) };
  class ResizeObserver { constructor(callback) { resize = callback; } observe() {} disconnect() {} }
  const { useArtworkSlot } = loadTs("lib/use-artwork-slot.ts",{
    react:host.react, "./artwork-image": { loadArtworkImage: (url,loaded) => { const request={url,loaded,cancelled:false}; requests.push(request); return ()=>{ request.cancelled=true; }; } },
  },{window,ResizeObserver});
  const descriptor = (session,revision) => ({ variants:[192,320,384,640].map(width=>({width,url:`http://suonelo-artwork.localhost/${session}/${revision}/${width}`})) });
  let art=descriptor("account-a","r1"), owner="album:1";
  const render=()=>host.render(()=>useArtworkSlot(ref,art,owner));
  render(); render(); requests.at(-1).loaded(requests.at(-1).url);
  assert.match(render().image,/r1\/192$/);
  window.devicePixelRatio=2; callbacks.get("density")(); render();
  assert.match(render().image,/r1\/192$/,"retain old while replacement loads");
  requests.at(-1).loaded(requests.at(-1).url); assert.match(render().image,/r1\/384$/);
  node.clientWidth=320; resize(); render(); assert.match(requests.at(-1).url,/640$/);
  owner="album:2"; assert.equal(render().image,undefined);
  art=descriptor("account-b","r2"); assert.equal(render().image,undefined);
  art=undefined; assert.equal(render().image,undefined); host.unmount(); assert.equal(requests.at(-1).cancelled,true);
});
