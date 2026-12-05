// Mount the pinned decorative renderer. Preserve its approved visual props.
const qedMilkyRoot=FO.createRoot(document.getElementById('qed-milky-root'));
let qedMilkyPalette='original';
let qedMilkyPaused=false;
let qedMilkyPageHidden=false;
let qedMilkyGetState=null;
let qedMilkyResizeFrame=0;
const qedMilkyFrameGates=new WeakSet();
const qedMilkyPalettes={
  original:{coreColor:'#f5f5ff',accentColor:'#ffe6ad',outerColor:'#e05c12'}
};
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
function qedApplyMilkyPause(){
  const state=qedMilkyGetState?.();if(!state)return;
  const next=qedMilkyPaused||qedMilkyPageHidden?'never':'always';
  if(state.frameloop!==next)state.setFrameloop(next);
}
function qedCaptureMilkyState(state){
  qedMilkyGetState=state.get;
  if(!qedMilkyFrameGates.has(state.gl)){
    const setFrameloop=state.setFrameloop;
    state.set({setFrameloop:next=>setFrameloop(qedMilkyPaused||qedMilkyPageHidden?'never':next)});
    qedMilkyFrameGates.add(state.gl);
  }
  qedApplyMilkyPause();
}
window.addEventListener('message',event=>{
  if(event.source!==parent||event.data?.type!=='qed-milky-settings')return;
  const colourChanged=Object.hasOwn(qedMilkyPalettes,event.data.palette)&&event.data.palette!==qedMilkyPalette;
  if(colourChanged)qedMilkyPalette=event.data.palette;
  if(typeof event.data.paused==='boolean')qedMilkyPaused=event.data.paused;
  if(colourChanged)qedRenderMilky();
  qedApplyMilkyPause();
  parent.postMessage({type:'qed-milky-state',palette:qedMilkyPalette,paused:qedMilkyPaused},'*');
});
// A viewport resize clears the canvas even while paused. Repaint once at the held time.
function qedPaintHeldMilky(){
  const state=qedMilkyGetState?.();
  if(!state||state.frameloop!=='never'||qedMilkyPageHidden)return;
  const running=state.clock.running,autoStart=state.clock.autoStart;
  state.clock.autoStart=false;state.clock.running=false;
  try{state.advance(state.clock.elapsedTime,false);}
  finally{state.clock.autoStart=autoStart;state.clock.running=running;state.clock.oldTime=performance.now();state.internal.frames=0;}
}
window.addEventListener('resize',()=>{
  cancelAnimationFrame(qedMilkyResizeFrame);
  qedMilkyResizeFrame=requestAnimationFrame(()=>{
    qedMilkyResizeFrame=requestAnimationFrame(qedPaintHeldMilky);
  });
});
window.addEventListener('pagehide',event=>{
  qedMilkyPageHidden=true;
  if(event.persisted)qedApplyMilkyPause();else qedMilkyRoot.unmount();
});
window.addEventListener('pageshow',()=>{qedMilkyPageHidden=false;qedApplyMilkyPause();});
window.addEventListener('error',event=>parent.postMessage({type:'qed-milky-error',message:event.message},'*'));
window.addEventListener('unhandledrejection',event=>parent.postMessage({type:'qed-milky-error',message:String(event.reason?.message||event.reason)},'*'));
qedRenderMilky();
