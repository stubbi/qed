// Behaviour checks for exact counts, held input, and motion preferences.
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import vm from 'node:vm';
import assert from 'node:assert/strict';
const source=readFileSync(fileURLToPath(new URL('../static/landing.js',import.meta.url)),'utf8');

async function mount(total,{reduced=false,initialFocus=false}={}){
  let now=0,id=0,intersection,backgroundLoads=0;
  const raf=new Map(),timers=new Map(),events=new Map(),messages=[];
  const make=()=>({dataset:{},textContent:'',hidden:false,events:new Map(),
    addEventListener(type,fn){this.events.set(type,fn);},
    setAttribute(name,value){this[name]=value;},
    animate(){return {finished:Promise.resolve(),cancel(){}};}
  });
  const root=make(),frame=make(),form=make(),input=make(),submit=make(),pause=make(),example=make(),qualifier=make(),digits=make();
  input.value='';qualifier.dataset.verifiedCount=String(total);digits.textContent=String(total);
  frame.contentWindow={postMessage(data){messages.push(data);}};
  root.dataset.backgroundSrc='/static/milky-way.test.js';
  root.querySelector=selector=>({'iframe':frame,'form':form,'.qs-pause':pause,'.qs-example':example,'.qs-qualifier':qualifier})[selector];
  form.querySelector=()=>input;form.contains=element=>element===input||element===submit;
  qualifier.querySelector=()=>digits;
  const document={hidden:false,activeElement:initialFocus?input:null,getElementById:()=>root,addEventListener:(type,fn)=>events.set('document:'+type,fn)};
  const window={addEventListener:(type,fn)=>events.set('window:'+type,fn),postMessage(data){messages.push(data);},requestIdleCallback(){}};
  const media={matches:reduced,addEventListener:(type,fn)=>events.set('media:'+type,fn)};
  const context=vm.createContext({document,window,matchMedia:()=>media,
    IntersectionObserver:class{constructor(fn){intersection=fn;}observe(){}disconnect(){}},
    requestAnimationFrame:fn=>{raf.set(++id,fn);return id;},cancelAnimationFrame:key=>raf.delete(key),
    setTimeout:(fn,delay)=>{timers.set(++id,{fn,at:now+delay});return id;},clearTimeout:key=>timers.delete(key),
    queueMicrotask,performance:{now:()=>now},Intl,
    // The background loader is separately checked against the pinned original bundle.
    loadRenderer(url){assert.equal(url,root.dataset.backgroundSrc);backgroundLoads++;return Promise.resolve();},
    Uint8Array,atob(){throw new Error('No WebGL document in behaviour checks');},MILKY_WAY_GZIP:''
  });
  await new vm.Script('(async()=>{'+source.replace('import(root.dataset.backgroundSrc)','loadRenderer(root.dataset.backgroundSrc)')+'})()').runInContext(context);
  async function flush(){for(let i=0;i<5;i++)await Promise.resolve();}
  async function advance(ms){
    now+=ms;
    const frames=[...raf.values()];raf.clear();for(const fn of frames)fn(now);
    for(const [key,timer] of [...timers])if(timer.at<=now){timers.delete(key);timer.fn();}
    await flush();
  }
  async function fire(element,type,event){element.events.get(type)?.(event);await flush();}
  function visible(value){intersection([{isIntersecting:value}]);}
  function ready(){events.get('window:message')({source:window,data:{type:'qed-milky-ready'}});}
  return {backgroundLoads,root,form,input,submit,pause,example,digits,media,document,messages,timers,events,visible,ready,advance,fire};
}

const hero=await mount(1234567);
assert.equal(hero.backgroundLoads,1,'The renderer starts loading without waiting for an idle callback or timer');
assert.equal(hero.digits.textContent,'1,234,567','The final server value remains readable before intersection');
hero.visible(true);hero.ready();
await hero.advance(475);
assert(Number(hero.digits.textContent.replaceAll(',',''))>0&&Number(hero.digits.textContent.replaceAll(',',''))<1234567,'Entrance counts toward the real value');
hero.document.activeElement=hero.input;
await hero.fire(hero.form,'focusin');
assert.equal(hero.digits.textContent,'1,234,567','Search focus finishes the exact count immediately');
assert.equal(hero.messages.at(-1).paused,true,'Search focus holds the scene');
hero.document.activeElement=null;
await hero.fire(hero.form,'focusout');
assert.equal(hero.messages.at(-1).paused,false,'Leaving search resumes the held scene');
await hero.advance(5000);
assert.equal(hero.digits.textContent,'1,234,567','The entrance never repeats');
assert.equal(hero.example.textContent,'Nat.Prime.two_le','Whole search examples advance');
assert.equal(hero.input.value,'','Examples never become a query');
await hero.fire(hero.form,'pointerenter');
const held=hero.example.textContent;
await hero.advance(6000);
assert.equal(hero.example.textContent,held,'Hover holds the current hint');
hero.input.value='my theorem';await hero.fire(hero.input,'input');
assert.equal(hero.root.dataset.hasQuery,'true');
await hero.fire(hero.form,'pointerleave');await hero.advance(6000);
assert.equal(hero.input.value,'my theorem','Typing is never overwritten');
hero.visible(false);
assert.equal(hero.messages.at(-1).paused,true,'Offscreen scenes stop');
hero.visible(true);hero.input.value='';await hero.fire(hero.input,'input');
hero.events.get('window:pagehide')({persisted:true});
assert.equal(hero.messages.at(-1).paused,true,'A cached page suspends its scene');
hero.events.get('window:pageshow')({persisted:true});
assert.equal(hero.messages.at(-1).paused,false,'Browser Back resumes a cached scene');

const still=await mount(42001,{reduced:true});still.visible(true);still.ready();await still.advance(15000);
assert.equal(still.digits.textContent,'42,001','Reduced motion uses the final value');
assert.equal(still.example.textContent,'infinitely many primes');
assert.equal(still.timers.size,0,'Reduced motion starts no example loop');
assert.equal(still.messages.at(-1).paused,true);
await still.fire(still.pause,'click');
assert.equal(still.pause.hidden,true,'Reduced motion makes the pause action redundant');
const manual=await mount(1200);manual.visible(true);manual.ready();
await manual.fire(manual.pause,'click');
assert.equal(manual.pause.textContent,'Resume');
assert.equal(manual.messages.at(-1).paused,true,'The pause action holds all hero motion');
await manual.advance(10000);
assert.equal(manual.example.textContent,'infinitely many primes');
await manual.fire(manual.pause,'click');
assert.equal(manual.messages.at(-1).paused,false);
const empty=await mount(0);empty.visible(true);await empty.advance(1000);
assert.equal(empty.digits.textContent,'0','A real zero is never inflated');
const large=await mount(9007199254740993n);large.visible(true);await large.advance(1000);
assert.equal(large.digits.textContent,'9,007,199,254,740,993','Every Postgres bigint stays exact');
const alreadyFocused=await mount(1234,{initialFocus:true});alreadyFocused.visible(true);alreadyFocused.ready();
assert.equal(alreadyFocused.messages.at(-1).paused,true,'Focus acquired before the module loads holds the scene');
assert.equal(alreadyFocused.digits.textContent,'1,234');
assert.equal(alreadyFocused.timers.size,0,'Early focus prevents example motion');
const keyboard=await mount(1234,{initialFocus:true});keyboard.visible(true);keyboard.ready();
keyboard.document.activeElement=keyboard.submit;
await keyboard.fire(keyboard.form,'focusout');
assert.equal(keyboard.messages.at(-1).paused,true,'Tabbing from input to Search keeps the scene held');
assert.equal(keyboard.timers.size,0,'Moving within search does not restart hints');
await keyboard.advance(5000);
assert.equal(keyboard.example.textContent,'infinitely many primes','Keyboard navigation preserves the held hint');
keyboard.document.activeElement=null;
await keyboard.fire(keyboard.form,'focusout');
assert.equal(keyboard.messages.at(-1).paused,false,'Leaving the whole search form resumes the scene');
const hidden=await mount(1234);hidden.visible(true);hidden.ready();await hidden.advance(200);
hidden.document.hidden=true;hidden.events.get('document:visibilitychange')();
assert.equal(hidden.messages.at(-1).paused,true,'Hidden tabs stop background animation');
assert.equal(hidden.digits.textContent,'1,234','Hiding a tab completes its count');
assert.equal(hidden.timers.size,0,'Hidden tabs schedule no hint motion');
const hiddenHint=hidden.example.textContent;await hidden.advance(10000);
assert.equal(hidden.example.textContent,hiddenHint,'Hints stay still while the tab is hidden');
hidden.document.hidden=false;hidden.events.get('document:visibilitychange')();
assert.equal(hidden.messages.at(-1).paused,false,'Returning to the tab resumes the held scene');
assert.equal(hidden.digits.textContent,'1,234','Returning does not replay the count entrance');
process.stdout.write('Registry hero keeps exact counts, user input, held motion, and reduced-motion behaviour.\n');
