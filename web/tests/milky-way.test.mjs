// Exercise the real R3F frame gate against a pending animation frame.
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
const dir=fileURLToPath(new URL('../',import.meta.url));
const source=readFileSync(dir+(process.argv[2]==='original'?'vendor/milky-way-preview.original.html':'static/milky-way.js'),'utf8');
const setter=source.match(/setFrameloop:u\(\(T="always"\)=>\{(.*?)\},"setFrameloop"\)/s);
const update=source.match(/function AA\(a,e,t\)\{(.*?)\}u\(AA,"update"\)/s);
assert(setter&&update,'Original R3F frame gate must remain identifiable');
let now=42000,angle=.9;
const clockClass=source.match(/const uC=(class uC\{.*?\});u\(uC,"Clock"\)/s);
assert(clockClass,'The original Three.js Clock must remain identifiable');
const Clock=new Function('performance','return '+clockClass[1])({now:()=>now});
const clock=new Clock();
clock.elapsedTime=12.5;clock.oldTime=now;clock.running=true;

const state={clock,frameloop:'always',internal:{frames:1,priority:0,subscribers:[{ref:{current(_s,dt){angle+=dt*.35*.18;}},store:{getState:()=>state}}]},gl:{render(){}},scene:{},camera:{}};
const setFrameloop=new Function('p','h','performance','return (T="always")=>{'+setter[1]+'}')( ()=>state,fn=>Object.assign(state,fn()),{now:()=>now});
const advance=new Function('let TT,ET;return function AA(a,e,t){'+update[1]+'}');
const run=advance();
function scheduledFrame(){if(state.frameloop==='always'||state.internal.frames>0)run(now,state);}
const before={elapsed:clock.elapsedTime,angle};
setFrameloop('never');scheduledFrame();
assert.equal(angle,before.angle,'Pausing with a pending frame must preserve the current orientation');
assert.equal(clock.elapsedTime,before.elapsed,'Pausing must preserve simulation time');
now+=120000;scheduledFrame();
assert.equal(angle,before.angle,'Paused wall time must not advance the scene');
setFrameloop('always');
assert.equal(clock.elapsedTime,before.elapsed,'Resuming must preserve simulation time');
now+=16;scheduledFrame();
assert(Math.abs(clock.elapsedTime-before.elapsed-.016)<1e-8,'Resume delta must exclude the paused interval');
assert(Math.abs(angle-before.angle-.016*.35*.18)<1e-8,'Resume must continue from the held orientation');
for(let i=0;i<5;i++){
  const held=clock.elapsedTime;setFrameloop('never');now+=15000;scheduledFrame();assert.equal(clock.elapsedTime,held);
  setFrameloop('always');now+=16;scheduledFrame();assert(Math.abs(clock.elapsedTime-held-.016)<1e-8);
}
// A paused canvas resize must render without advancing simulation time.
const bridge=readFileSync(dir+'vendor/milky-way-bridge.js','utf8');
const repaint=bridge.match(/function qedPaintHeldMilky\(\)\{(.*?)\n\}/s);
const heldAdvance=bridge.match(/function qedAdvanceMilky\(state,time\)\{.*?\n\}/s);
assert(repaint&&heldAdvance,'Held repaint remains identifiable');
setFrameloop('never');
const resizedAt={elapsed:clock.elapsedTime,angle};now+=2000;
state.advance=(timestamp)=>run(timestamp,state);
new Function('qedMilkyGetState','qedMilkyPageHidden','performance',heldAdvance[0]+repaint[1])(()=>state,false,{now:()=>now});
assert.equal(angle,resizedAt.angle,'A paused resize keeps the held orientation');
assert.equal(clock.elapsedTime,resizedAt.elapsed,'A paused resize keeps simulation time');
assert.equal(clock.autoStart,true,'A held repaint restores clock auto-start');
assert.equal(clock.running,true,'A held repaint restores the running flag');
setFrameloop('always');now+=16;scheduledFrame();
assert(Math.abs(angle-resizedAt.angle-.016*.35*.18)<1e-8,'Resume after resize excludes paused wall time');
process.stdout.write('Pause/resume preserves orientation, time, and pending-frame state across six cycles.\n');

// Narrow framing is based on the current viewport and leaves the approved desktop scene intact.
const position=bridge.match(/function qedGalaxyPosition\(width\)\{(.*?)\n\}/s);
assert(position,'The responsive scene position must remain identifiable');
const galaxyPosition=new Function('width',position[1]);
for(const width of [320,390,639])assert.deepEqual(galaxyPosition(width),[0,.5,0]);
for(const width of [640,768,1280,1920])assert.deepEqual(galaxyPosition(width),[-1.2,.5,0]);
assert(source.includes('position:qedGalaxyPosition(E.width)'), 'The generated scene uses responsive framing');
assert(source.includes('width:window.innerWidth'), 'Resize updates the framing width');
assert(!source.includes('document.readyState==="complete"?P():window.addEventListener("load",P,{once:!0})'), 'Startup must not wait for the window load event');
