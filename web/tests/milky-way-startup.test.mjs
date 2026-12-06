// The live renderer must replace the still without a visible change: it holds frame zero
// through its warm-up, shows the canvas with the still's framing, then eases time in.
// Runs the real bridge against the bundled R3F frame update and Three.js clock.
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import vm from 'node:vm';
import assert from 'node:assert/strict';

const dir=fileURLToPath(new URL('../',import.meta.url));
const bundle=readFileSync(dir+'static/milky-way.js','utf8');
const bridge=readFileSync(dir+'vendor/milky-way-bridge.js','utf8');
const setter=bundle.match(/setFrameloop:u\(\(T="always"\)=>\{(.*?)\},"setFrameloop"\)/s);
const update=bundle.match(/function AA\(a,e,t\)\{(.*?)\}u\(AA,"update"\)/s);
const clockClass=bundle.match(/const uC=(class uC\{.*?\});u\(uC,"Clock"\)/s);
assert(setter&&update&&clockClass,'The bundled R3F frame update and clock must remain identifiable');
assert(bundle.includes(bridge),'The generated module contains the current bridge');
assert(bundle.includes('qedMilkySceneReady();parent.postMessage({type:"qed-milky-ready"}'),'The warm-up hands over to the bridge');
for(const shader of ['vec2 center = (uv - 0.5) * qedFrame.xy;','radius * texelSize * qedFrame.zw;','float d=length((uv-center)*qedFrame.xy);'])
  assert(bundle.includes(shader),'Screen-space effects can take the still framing: '+shader);

function mount({still=true,width=1440,height=800,source='/static/milky-way-wide-2x.0123456789.webp',devicePixelRatio=2}={}){
  let now=1000,id=0;
  const frames=new Map(),timers=new Map(),handlers=new Map(),posted=[];
  const performance={now:()=>now};
  const Clock=new Function('performance','return '+clockClass[1])(performance);
  const run=new Function('let TT,ET;return function AA(a,e,t){'+update[1]+'}')();
  const element={dataset:{}};
  const image=still?{complete:true,currentSrc:source,naturalWidth:1800,naturalHeight:900,getBoundingClientRect:()=>({width,height})}:{complete:false,currentSrc:'',naturalWidth:0,naturalHeight:0};
  const window={devicePixelRatio,addEventListener:(type,fn)=>handlers.set(type,fn),postMessage:data=>posted.push(data)};
  const context=vm.createContext({
    window,parent:window,innerWidth:width,innerHeight:height,performance,
    document:{getElementById:()=>element,querySelector:()=>image},
    FO:{createRoot:()=>({render(){},unmount(){}})},At:{jsx:()=>({})},Dm:{StrictMode:{}},r7:{},
    requestAnimationFrame:fn=>{frames.set(++id,fn);return id;},cancelAnimationFrame:key=>frames.delete(key),
    setTimeout:(fn,delay)=>{timers.set(++id,{fn,at:now+delay});return id;},clearTimeout:key=>timers.delete(key)
  });
  new vm.Script(bridge).runInContext(context);
  const evaluate=code=>new vm.Script(code).runInContext(context);

  // A scene with the original's moving parts: an orientation advanced by frame time, the
  // 24-frame warm-up, the nebula that mounts after it, point sizes, and the camera.
  const scene={angle:0,deltas:[],warm:0,objects:[{material:{uniforms:{uParticleSize:{value:.6}},userData:{}}},{material:{isPointsMaterial:true,sizeAttenuation:true,size:.055,userData:{}}}]};
  const smoke={material:{uniforms:{uParticleSize:{value:.6},uTime:{value:0}},userData:{}}};
  const effect={uniforms:new Map([['qedFrame',{value:{x:1,y:1,z:1,w:1}}]])};
  context.effect=effect;evaluate('qedFrameEffects.add(effect)');
  const state={clock:new Clock(),frameloop:'always',internal:{frames:0,priority:0,subscribers:[]},gl:{render(){}},
    camera:{zoom:1,updateProjectionMatrix(){}},scene:{traverse(fn){for(const object of scene.objects)fn(object);}}};
  state.get=()=>state;state.set=patch=>Object.assign(state,patch);
  state.setFrameloop=new Function('p','h','performance','return (T="always")=>{'+setter[1]+'}')(()=>state,fn=>Object.assign(state,fn()),performance);
  state.advance=timestamp=>run(timestamp,state);
  state.internal.subscribers.push({store:{getState:()=>state},ref:{current(_state,delta){
    scene.angle+=delta*.35*.18;scene.deltas.push(delta);
    if(++scene.warm===24){
      context.qedMilkySceneReady();
      handlers.get('message')({source:window,data:{type:'qed-milky-settings',palette:'original',paused:settings.paused}});
      mountSmoke=true;
    }else if(mountSmoke&&!scene.objects.includes(smoke)){
      scene.objects.push(smoke);
    }
  }}});
  const settings={paused:false};let mountSmoke=false;
  context.qedCaptureMilkyState(state);
  function message(paused){settings.paused=paused;handlers.get('message')({source:window,data:{type:'qed-milky-settings',palette:'original',paused}});}
  // One display frame: the bridge's frame callbacks, then the R3F loop when it runs on its own.
  // Wall time that passes with no frames: a background tab or the back/forward cache.
  function wait(ms){now+=ms;}
  function frame(ms=16){
    now+=ms;
    for(const [key,timer] of [...timers])if(timer.at<=now){timers.delete(key);timer.fn();}
    const queued=[...frames.values()];frames.clear();for(const fn of queued)fn(now);
    if(state.frameloop==='always'||state.internal.frames>0)run(now,state);
  }
  return {state,scene,smoke,effect,element,frame,wait,message,evaluate,handlers,settings,context};
}

// A slow device: a second of wall time between warm-up frames must not move the scene.
const hero=mount();
hero.settings.paused=true;
for(let i=0;i<40;i++)hero.frame(1000);
assert.equal(hero.scene.angle,0,'Warm-up frames hold frame zero however long they take');
assert(hero.scene.deltas.length>=24+3&&hero.scene.deltas.every(delta=>delta===0),'Every warm-up frame has a zero time step');
assert.equal(hero.state.clock.elapsedTime,0);
assert.equal(hero.state.frameloop,'never','The R3F loop stays held during startup');
assert.equal(hero.element.dataset.scene,undefined,'While motion is held, the still shows frame zero');
const heldFrames=hero.scene.deltas.length;
for(let i=0;i<10;i++)hero.frame(1000);
assert.equal(hero.scene.deltas.length,heldFrames,'A held frame zero renders nothing more');

// Motion allowed: the canvas appears with the still's framing and no time has passed.
hero.message(false);
assert.equal(hero.element.dataset.scene,'shown');
assert.equal(hero.state.clock.elapsedTime,0);
assert.equal(hero.scene.angle,0);
const frame=hero.effect.uniforms.get('qedFrame').value;
const scale=Math.max(1440/1800,800/900);
assert(Math.abs(frame.x-1440/(scale*1800))<1e-12&&frame.y===1,'Screen-space effects see the still window');
assert(Math.abs(frame.z-scale)<1e-12&&Math.abs(frame.w-scale)<1e-12,'Blur radius follows the still scale');
assert(Math.abs(hero.scene.objects[0].material.uniforms.uParticleSize.value-.6*scale)<1e-12,'Particle size follows the still scale');
assert(Math.abs(hero.smoke.material.uniforms.uParticleSize.value-.6*scale)<1e-12,'The nebula follows the still scale');
assert.equal(hero.state.camera.zoom,1,'A still that covers by height needs no zoom');

// The crossfade finishes on the held frame before time starts.
for(let i=0;i<24;i++)hero.frame(16);
assert.equal(hero.element.dataset.scene,'shown','The crossfade runs on the held frame');
assert.equal(hero.state.clock.elapsedTime,0);
for(let i=0;i<3;i++)hero.frame(16);
assert.equal(hero.element.dataset.scene,'settled');
const easeStart=hero.scene.deltas.length;
for(let i=0;i<30;i++)hero.frame(16);
const early=hero.scene.deltas.slice(easeStart);
assert(early.length>=25&&early.every(delta=>delta>=0),'Time only moves forward');
assert(early.slice(0,5).every(delta=>delta<.0005),'Motion starts from rest');
for(let i=1;i<early.length;i++)assert(early[i]>=early[i-1]-1e-12,'Motion accelerates without a step');

// Halfway through, the framing is still between the still and the original.
const mid=hero.effect.uniforms.get('qedFrame').value;
assert(mid.x>1440/(scale*1800)&&mid.x<1,'The framing eases gradually');

// A pause during the ease holds the scene and resumes without a jump.
hero.message(true);
const paused={time:hero.state.clock.elapsedTime,angle:hero.scene.angle,frames:hero.scene.deltas.length};
for(let i=0;i<30;i++)hero.frame(1000);
assert.equal(hero.state.clock.elapsedTime,paused.time);assert.equal(hero.scene.angle,paused.angle);
hero.message(false);
for(let i=0;i<3;i++)hero.frame(16);
const resumed=hero.scene.deltas.slice(paused.frames);
assert(resumed.every(delta=>delta>=0&&delta<.017),'Resume continues the ease from where it stopped');

// Suspended without a paused frame: neither a background tab nor the back/forward cache may
// count the hidden interval when the ease resumes.
for(const suspend of [
  ()=>{hero.message(true);hero.wait(30000);hero.message(false);},
  ()=>{hero.handlers.get('pagehide')({persisted:true});hero.wait(30000);hero.handlers.get('pageshow')({persisted:true});}
]){
  const before={time:hero.state.clock.elapsedTime,elapsed:hero.evaluate('qedStartup.elapsed'),frames:hero.scene.deltas.length};
  suspend();
  hero.frame(16);
  assert(hero.evaluate('qedStartup.elapsed')-before.elapsed<1e-9,'The first resumed frame does not count suspended time');
  assert(hero.scene.deltas.slice(before.frames).every(delta=>delta<1e-9),'The scene does not step over suspended time');
  hero.frame(16);
  assert(Math.abs(hero.evaluate('qedStartup.elapsed')-before.elapsed-.016)<1e-9,'The ease continues at the frame rate');
}

for(let i=0;i<200&&hero.state.frameloop!=='always';i++)hero.frame(16);
assert.equal(hero.state.frameloop,'always','After the ease the original frame loop runs');
const easedTime=hero.state.clock.elapsedTime;
// Motion reaches full speed after 1.6 s (half of that in scene time); the framing lands at 3 s.
assert(Math.abs(easedTime-(.8+1.4))<.03,'Scene time follows the motion ease, then runs at full speed');
assert.deepEqual({...frame},{x:1,y:1,z:1,w:1},'The original screen-space effects return exactly');
assert.equal(hero.scene.objects[0].material.uniforms.uParticleSize.value,.6);
assert.equal(hero.smoke.material.uniforms.uParticleSize.value,.6);
assert.equal(hero.state.camera.zoom,1);
const handover=hero.scene.deltas.length;
for(let i=0;i<3;i++)hero.frame(16);
const live=hero.scene.deltas.slice(handover);
assert(live.length===3&&live.every(delta=>Math.abs(delta-.016)<1e-6),'The live loop continues at full speed from the eased time');
assert(Math.abs(hero.state.clock.elapsedTime-easedTime-.048)<1e-9,'Scene time continues without a reset');
process.stdout.write('Startup holds frame zero, shows the canvas on the still frame, and eases into motion.\n');

// No still on screen: show the canvas at once, even when motion is held. The hero is never black.
const bare=mount({still:false});
bare.settings.paused=true;
for(let i=0;i<40;i++)bare.frame(16);
assert.equal(bare.element.dataset.scene,'shown');
assert.deepEqual({...bare.effect.uniforms.get('qedFrame').value},{x:1,y:1,z:1,w:1},'Without a still the original framing applies');
assert.equal(bare.state.clock.elapsedTime,0);

// A still cropped by width needs the camera zoom of the still for the first frame.
const ultra=mount({width:2400,height:800});
for(let i=0;i<40;i++)ultra.frame(16);
assert.equal(ultra.element.dataset.scene,'shown');
assert(Math.abs(ultra.state.camera.zoom-(2400/1800)*900/800)<1e-12,'The first frame takes the scale of a width-cropped still');
assert(Math.abs(ultra.scene.objects[1].material.size-.055*ultra.state.camera.zoom)<1e-12,'Distance-scaled stars follow the zoom');
process.stdout.write('Without a still the canvas shows at once; cropped stills set the first frame zoom.\n');

// The canvas draws at the density of the displayed still, so capped sprite sizes match it.
for(const [source,devicePixelRatio,density] of [
  ['/static/milky-way-desktop-2x.0123456789.webp',1.75,2],
  ['/static/milky-way-wide-medium-1_5x.0123456789.webp',1.25,1.5],
  ['/static/milky-way-mobile-wide.0123456789.webp',1.1,1],
  ['',3,2],['',1.25,1.25],['',.9,1]
])assert.equal(mount({source,devicePixelRatio,still:Boolean(source)}).context.qedRenderDensity(),density,source||String(devicePixelRatio));
assert(bundle.includes('dpr:qedRenderDensity()')&&bundle.split('uPixelRatio:{value:qedRenderDensity()}').length===3,'Canvas and sprites use one density');
process.stdout.write('Canvas and sprites draw at the density of the displayed still.\n');
