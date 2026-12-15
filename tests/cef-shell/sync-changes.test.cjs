"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const {randomUUID} = require("node:crypto");
const {applyPage, stored, storageKey, mount} = require("../../cef-host/extension/sync-changes.js");
const D = require("./fake-dom.cjs");

const initial = () => ({generation:randomUUID(),cursor:0,seen:0,rows:[]});
const change = (id,cursor,kind,title,version=1) => ({id,cursor,kind,version,...(title ? {title} : {})});
const page = (changes,next_cursor,has_more=false) => ({changes,next_cursor,has_more});
const success = body => ({ok:true,status:200,body});

test("metadata checkpoints keep the known kind of a tombstone without guessing from its ID", () => {
  const before = applyPage(initial(), page([
    change("naru-tabgroup-reading",1,"bookmark","북마크"), change("folder",2,"folder","폴더"),
    change("ignored",3,"other"), change("naru-tabgroup-weekend",4,"group","그룹"),
  ],4,true));
  const next = applyPage(before, page([change("naru-tabgroup-reading",5,"deleted",null,2),
    change("naru-tabgroup-untitled",6,"deleted"),change("folder",7,"other",null,2)],7));
  assert.deepEqual(next.rows.map(r=>[r.id,r.kind,r.title,r.deleted]),[
    ["naru-tabgroup-reading","bookmark","북마크",true],["naru-tabgroup-weekend","group","그룹",false],
    ["naru-tabgroup-untitled","unknown","",true],
  ]);
  assert.equal(stored(next),next);
  for (const broken of [page([],8),page([],7,true),page([change("x",6,"bookmark","x")],6),
    page([change("dup",8,"bookmark","x"),change("dup",9,"bookmark","x",2)],9),
    page([change("bad-group",8,"group","x")],8),page([change("naru-tabgroup-reading",8,"deleted",null,2)],8)])
    assert.throws(()=>applyPage(next,broken));
  assert.equal(next.cursor,7);
});

const shortcutId = "naru-newtab-shortcuts-v1";
function harness(command, data={}, save=async (patch)=>Object.assign(data,structuredClone(patch)),
    shortcut=()=>success({id:shortcutId,version:0,deleted:false})) {
  const doc = D.makeDoc(), win = D.fakeWin(), nodes = new Map(), requests=[];
  doc.getElementById = id => {
    if (!nodes.has(id)) nodes.set(id,doc.createElement("div"));
    return nodes.get(id);
  };
  const el = name=>doc.getElementById("sync-changes-"+name);
  el("list").replaceChildren = function () { while (this.children.length) this.removeChild(this.children[0]); };
  const input = name=>doc.getElementById("sync-"+name);
  win.crypto = {randomUUID};
  win.navigator = {locks:{request:(_key,fn)=>fn()}};
  const area = {get:async key=>Object.hasOwn(data,key)?{[key]:structuredClone(data[key])}:{},
    set:save, remove:async key=>{delete data[key];}};
  mount({doc,win,chrome:{storage:{local:area}},api:{command:async c=>{if (c.operation === "shortcut_change_metadata") return shortcut(c); requests.push(c); return command(c);}}});
  input("endpoint").value="https://sync.example.test";
  input("account").value="my-account";
  input("token").value="reader."+"A".repeat(43);
  input("token").fire("input");
  const key=storageKey({endpoint:input("endpoint").value,account_id:input("account").value});
  return {el,input,data,key,requests};
}

test("a disconnected second page resumes at the saved cursor, and a storage failure leaves the checkpoint intact", async () => {
  let disconnected=true, full=false;
  const data={}, h=harness(c=> {
    if (c.body.after===0) return success(page([change("a",1,"bookmark","first")],1,true));
    if (disconnected) throw new Error("offline");
    return success(page([change("b",2,"folder","second")],2));
  },data,async p=>{if(full) throw Error("quota"); Object.assign(data,structuredClone(p));});
  await h.el("fetch").click();
  assert.equal(data[h.key].cursor,1);
  assert.equal(h.el("list").children.length,1);
  disconnected=false; full=true;
  await h.el("fetch").click();
  assert.equal(data[h.key].cursor,1);
  full=false;
  await h.el("fetch").click();
  assert.deepEqual(h.requests.map(c=>c.body.after),[0,1,1,1]);
  assert.equal(data[h.key].cursor,2);
  assert.ok(!JSON.stringify(data).includes(h.input("token").value));
  const other=harness(()=>{throw Error("unexpected server call");},data);
  await other.el("local").click();
  assert.equal(other.el("list").children.length,2);
  other.input("account").value="different"; await other.input("account").fire("input");
  await other.el("local").click();
  assert.equal(other.el("list").children.length,0);
  assert.equal(other.requests.length,0);
});

test("shortcut versions share an inbox with a same-ID bookmark but keep a separate read position", async () => {
  let version = 3, deleted = false, reviews = 0;
  const history = applyPage(initial(), page([change(shortcutId,1,"bookmark","원래 북마크")],1));
  const h = harness(() => success(page([],1)), {}, undefined,
    () => success({id:shortcutId, version, deleted}));
  h.data[h.key] = {...history,seen:1};
  h.input("shortcuts-read").addEventListener("click",()=>{ reviews++; });
  await h.el("fetch").click();
  assert.deepEqual(h.data[h.key].shortcuts,{version:3,deleted:false,seen:0});
  assert.equal(h.el("list").children.length,1);
  assert.equal(h.el("list").children[0].getAttribute("data-change-kind"),"shortcuts");
  await h.el("list").children[0].children[2].click();
  assert.equal(reviews,1);
  // An older window marks only the shortcut version which it displayed.
  h.data[h.key].shortcuts.version=4;
  await h.el("seen").click();
  assert.equal(h.data[h.key].shortcuts.seen,3);
  assert.equal(h.el("list").children.length,1);
  version=5; deleted=true;
  await h.el("fetch").click();
  await h.el("history").fire("change");
  assert.equal(h.el("list").children[0].getAttribute("data-change-deleted"),"true");
  assert.equal(h.el("list").children[0].children.length,2);
  assert.deepEqual(h.data[h.key].rows,history.rows);
  version=2;
  await h.el("fetch").click();
  assert.equal(h.data[h.key].shortcuts.version,5);
  assert.match(h.el("status").textContent,/버전/);
});

test("an old window cannot mark a later change read and switching accounts during a fetch discards its reply", async () => {
  const data={};
  const a=harness(()=>success(page([change("one",1,"folder","폴더")],1)),data);
  await a.el("fetch").click();
  const b=harness(()=>success(page([change("two",2,"bookmark","북마크")],2)),data);
  await b.el("fetch").click(); await a.el("seen").click();
  assert.equal(data[a.key].seen,1);
  assert.equal(a.el("list").children[0].getAttribute("data-change-id"),"two");
  a.el("history").checked = true; await a.el("history").fire("change");
  assert.deepEqual(a.el("list").children.map(row=>row.getAttribute("data-change-id")),["two","one"]);
  assert.equal(a.requests.length,1);
  let release, started;
  const wait=new Promise(resolve=>{started=resolve;});
  const slow=harness(()=>{started();return new Promise(resolve=>{release=resolve;});},data);
  const fetching=slow.el("fetch").click();
  await wait;
  slow.input("account").value="another"; await slow.input("account").fire("input");
  release(success(page([change("three",3,"bookmark","private title")],3)));
  await fetching;
  assert.equal(data[a.key].cursor,2);
  assert.equal(slow.el("list").children.length,0);
});

test("a server rollback requires an explicit local reset before reading from zero again", async () => {
  const state=applyPage(initial(),page([change("one",1,"bookmark","하나")],1));
  const h=harness(c=>c.body.after?{ok:true,status:400,body:{error:"cursor_ahead",current_cursor:0}}:success(page([],0)));
  h.data[h.key]=state;
  await h.el("fetch").click();
  assert.equal(h.data[h.key].cursor,1); assert.equal(h.el("reset").hidden,false);
  await h.el("reset").click(); await h.el("reset-no").click();
  assert.equal(h.data[h.key].cursor,1);
  await h.el("reset").click(); await h.el("reset-yes").click();
  await h.el("fetch").click();
  assert.equal(h.data[h.key].cursor,0); assert.notEqual(h.data[h.key].generation,state.generation);
  assert.deepEqual(h.requests.map(c=>c.body.after),[1,0]);
});
