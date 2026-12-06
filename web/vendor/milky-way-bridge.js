// Mount the pinned decorative renderer. Preserve its approved visual props.
const qedMilkyElement=document.getElementById('qed-milky-root');
const qedMilkyRoot=FO.createRoot(qedMilkyElement);
let qedMilkyPalette='original';
let qedMilkyPaused=false;
let qedMilkyPageHidden=false;
let qedMilkySettingsSeen=false;
let qedMilkyGetState=null;
let qedMilkyResizeFrame=0;
const qedMilkyFrameGates=new WeakSet();
const qedMilkyPalettes={
  original:{coreColor:'#f5f5ff',accentColor:'#ffe6ad',outerColor:'#e05c12'}
};
// Screen-space effects that can take the framing of the still during the handoff.
const qedFrameEffects=new Set();
// Every still shows frame zero: the scene after the warm-up, before any time has passed.
// Startup renders that frame with time held at zero, shows the canvas over the still only
// once it holds the same frame, and then lets time and the still's framing ease out.
// The framing eases more slowly: a slow change at the edges of the view goes unnoticed.
const qedRevealMs=400,qedMotionSeconds=1.6,qedFramingSeconds=3,qedSettleFrames=3;
const qedStartup={phase:'warm',settle:0,frame:0,timer:0,last:0,elapsed:0,time:0,shownAt:0,still:null};
// The density of the displayed still: 1, 1.5 or 2. Without one, the original capped density.
function qedRenderDensity(){
  const source=document.querySelector('#qed-home .qs-poster img')?.currentSrc||'';
  if(/\/milky-way-[^/]*-2x\.[^/]*$/.test(source))return 2;
  if(/\/milky-way-[^/]*-1_5x\.[^/]*$/.test(source))return 1.5;
  if(/\/milky-way-[^/]*\.webp$/.test(source))return 1;
  return Math.max(1,Math.min(2,window.devicePixelRatio||1));
}
// The original wide framing puts the galaxy outside a narrow camera frustum.
function qedGalaxyPosition(width){
  return width<640?[0,.5,0]:[-1.2,.5,0];
}
function qedRenderMilky(){
  qedMilkyRoot.render(At.jsx(Dm.StrictMode,{children:At.jsx('div',{
    className:'qed-milky-canvas',
    children:At.jsx(r7,{particleSize:.6,rotationSpeed:.35,mouseInfluence:true,...qedMilkyPalettes[qedMilkyPalette]})
  })}));
}
function qedMilkyHeld(){
  return qedMilkyPaused||qedMilkyPageHidden||qedStartup.phase!=='live';
}
function qedApplyMilkyPause(){
  const state=qedMilkyGetState?.();if(!state)return;
  const next=qedMilkyHeld()?'never':'always';
  if(state.frameloop!==next)state.setFrameloop(next);
}
function qedCaptureMilkyState(state){
  qedMilkyGetState=state.get;
  if(!qedMilkyFrameGates.has(state.gl)){
    const setFrameloop=state.setFrameloop;
    state.set({setFrameloop:next=>setFrameloop(qedMilkyHeld()?'never':next)});
    qedMilkyFrameGates.add(state.gl);
  }
  qedApplyMilkyPause();
  qedStartupNext();
}
function qedMilkySceneReady(){
  if(qedStartup.phase==='warm')qedStartup.phase='settle';
}
// Smootherstep: zero slope at both ends, so motion starts and the framing lands without a step.
function qedEase(x){
  return x*x*x*(x*(x*6-15)+10);
}
// The displayed still, as the scale and window it applies to the scene. Null when none shows.
function qedStillFrame(){
  const image=document.querySelector('#qed-home .qs-poster img');
  if(!image||!image.complete||!image.naturalWidth||!image.naturalHeight)return null;
  const box=image.getBoundingClientRect();
  if(!box.width||!box.height)return null;
  // naturalWidth is density-corrected: the capture geometry in CSS pixels. object-fit: cover.
  const width=image.naturalWidth,height=image.naturalHeight;
  const scale=Math.max(box.width/width,box.height/height);
  return {
    x:box.width/(scale*width),y:box.height/(scale*height),
    blurX:scale*innerWidth/box.width,blurY:scale*innerHeight/box.height,
    zoom:scale*height/box.height,size:scale
  };
}
// Blend from the still's framing (k = 0) to the original renderer (k = 1).
function qedApplyFrame(k){
  const state=qedMilkyGetState?.();if(!state)return;
  const still=qedStartup.still;
  const mix=key=>!still||k>=1?1:still[key]+(1-still[key])*k;
  for(const effect of qedFrameEffects){
    const frame=effect.uniforms.get('qedFrame').value;
    frame.x=mix('x');frame.y=mix('y');frame.z=mix('blurX');frame.w=mix('blurY');
  }
  const zoom=mix('zoom');
  if(state.camera.zoom!==zoom){state.camera.zoom=zoom;state.camera.updateProjectionMatrix();}
  // Particle sizes are fixed in screen pixels, so a scaled still scales them too.
  state.scene.traverse(object=>{
    const material=object.material;if(!material)return;
    if(material.uniforms?.uParticleSize){
      material.userData.qedSize??=material.uniforms.uParticleSize.value;
      material.uniforms.uParticleSize.value=material.userData.qedSize*mix('size');
    }else if(material.isPointsMaterial&&material.sizeAttenuation){
      material.userData.qedSize??=material.size;
      material.size=material.userData.qedSize*zoom;
    }
  });
}
// Render one held frame at a given simulation time. The clock must not run during the call:
// the frame loop's held branch would otherwise take the wall time as a step.
function qedAdvanceMilky(state,time){
  const running=state.clock.running,autoStart=state.clock.autoStart;
  state.clock.autoStart=false;state.clock.running=false;
  try{state.advance(time,false);}
  finally{state.clock.autoStart=autoStart;state.clock.running=running;state.clock.oldTime=performance.now();state.internal.frames=0;}
}
function qedSmokeMounted(state){
  let mounted=false;
  state.scene.traverse(object=>{if(object.material?.uniforms?.uTime)mounted=true;});
  return mounted;
}
// Held or hidden: the next easing frame starts a new interval. A background tab or the
// back/forward cache may run no frame in between, so this cannot wait for one.
function qedStartupSuspend(){
  qedStartup.last=0;
}
function qedStartupSchedule(){
  if(!qedStartup.frame)qedStartup.frame=requestAnimationFrame(qedStartupTick);
}
function qedStartupTick(now){
  const startup=qedStartup;startup.frame=0;
  const state=qedMilkyGetState?.();
  if(!state||qedMilkyPageHidden)return;
  if(startup.phase==='warm'||startup.phase==='settle'){
    // Time stays at zero: these frames compile shaders and fill the buffers, nothing moves.
    qedAdvanceMilky(state,0);
    if(startup.phase==='settle'&&qedSmokeMounted(state)&&++startup.settle>=qedSettleFrames){
      startup.phase='held';qedStartupNext();
    }else qedStartupSchedule();
    return;
  }
  if(startup.phase!=='ease'||qedMilkyPaused){startup.last=0;return;}
  const delta=startup.last?Math.min(.1,(now-startup.last)/1000):0;
  startup.last=now;
  startup.elapsed+=delta;
  startup.time+=delta*qedEase(Math.min(1,startup.elapsed/qedMotionSeconds));
  qedApplyFrame(qedEase(Math.min(1,startup.elapsed/qedFramingSeconds)));
  qedAdvanceMilky(state,startup.time);
  if(startup.elapsed<Math.max(qedMotionSeconds,qedFramingSeconds)){qedStartupSchedule();return;}
  startup.phase='live';
  qedApplyMilkyPause();
}
function qedStartupNext(){
  const startup=qedStartup,state=qedMilkyGetState?.();
  if(!state||qedMilkyPageHidden)return;
  if(startup.phase==='warm'||startup.phase==='settle'){qedStartupSchedule();return;}
  if(startup.phase==='ease'){if(!qedMilkyPaused)qedStartupSchedule();return;}
  if(startup.phase!=='held')return;
  if(!startup.shownAt){
    const still=qedStillFrame();
    // While motion is held, the still already shows this frame. Without a still, show the canvas.
    if(still&&(qedMilkyPaused||!qedMilkySettingsSeen))return;
    startup.still=still;
    qedApplyFrame(0);
    qedAdvanceMilky(state,0);
    startup.shownAt=performance.now();
    qedMilkyElement.dataset.scene='shown';
  }
  if(qedMilkyPaused||startup.timer)return;
  // Let the crossfade finish on the held frame before time starts.
  startup.timer=setTimeout(()=>{
    startup.timer=0;
    if(startup.phase!=='held'||qedMilkyPaused||qedMilkyPageHidden)return;
    qedMilkyElement.dataset.scene='settled';
    startup.phase='ease';startup.last=0;
    qedStartupSchedule();
  },Math.max(0,startup.shownAt+qedRevealMs-performance.now()));
}
window.addEventListener('message',event=>{
  if(event.source!==parent||event.data?.type!=='qed-milky-settings')return;
  const colourChanged=Object.hasOwn(qedMilkyPalettes,event.data.palette)&&event.data.palette!==qedMilkyPalette;
  if(colourChanged)qedMilkyPalette=event.data.palette;
  if(typeof event.data.paused==='boolean')qedMilkyPaused=event.data.paused;
  if(qedMilkyPaused)qedStartupSuspend();
  qedMilkySettingsSeen=true;
  if(colourChanged)qedRenderMilky();
  qedApplyMilkyPause();
  qedStartupNext();
  parent.postMessage({type:'qed-milky-state',palette:qedMilkyPalette,paused:qedMilkyPaused},'*');
});
// A viewport resize clears the canvas even while paused. Repaint once at the held time.
function qedPaintHeldMilky(){
  const state=qedMilkyGetState?.();
  if(!state||state.frameloop!=='never'||qedMilkyPageHidden)return;
  qedAdvanceMilky(state,state.clock.elapsedTime);
}
window.addEventListener('resize',()=>{
  // A new still or display density changes the canvas density. Keep the sprites in step.
  const density=qedRenderDensity();
  qedMilkyGetState?.()?.scene.traverse(object=>{
    const uniform=object.material?.uniforms?.uPixelRatio;
    if(uniform)uniform.value=density;
  });
  cancelAnimationFrame(qedMilkyResizeFrame);
  qedMilkyResizeFrame=requestAnimationFrame(()=>{
    qedMilkyResizeFrame=requestAnimationFrame(qedPaintHeldMilky);
  });
});
window.addEventListener('pagehide',event=>{
  qedMilkyPageHidden=true;
  qedStartupSuspend();
  if(event.persisted)qedApplyMilkyPause();else qedMilkyRoot.unmount();
});
window.addEventListener('pageshow',()=>{qedMilkyPageHidden=false;qedApplyMilkyPause();qedStartupNext();});
window.addEventListener('error',event=>parent.postMessage({type:'qed-milky-error',message:event.message},'*'));
window.addEventListener('unhandledrejection',event=>parent.postMessage({type:'qed-milky-error',message:String(event.reason?.message||event.reason)},'*'));
qedRenderMilky();
