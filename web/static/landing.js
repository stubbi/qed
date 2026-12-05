// The approved copper background is shared with the pinned component reference.
const root=document.getElementById('qed-home');
const form=root.querySelector('form'),input=form.querySelector('input');
const pauseButton=root.querySelector('.qs-pause'),example=root.querySelector('.qs-example');
const qualifier=root.querySelector('.qs-qualifier'),digits=qualifier.querySelector('.qs-count');
const reduce=matchMedia('(prefers-reduced-motion: reduce)');
const examples=['infinitely many primes','Nat.Prime.two_le','quadratic reciprocity'];
const count=BigInt(qualifier.dataset.verifiedCount),format=new Intl.NumberFormat('en');
let paused=false,focused=form.contains(document.activeElement),hovered=false,onscreen=false,ready=false,suspended=false;
let exampleIndex=0,exampleTimer=0,exampleAnimation=null,exampleGeneration=0;
let countStarted=false,countFrame=0,countAnimation=null;

function motionStopped(){return paused||focused||!onscreen||document.hidden||reduce.matches||suspended;}
function send(){
  if(ready)window.postMessage({type:'qed-milky-settings',palette:'original',paused:motionStopped()},'*');
}
function stopExamples(){
  clearTimeout(exampleTimer);exampleTimer=0;exampleGeneration++;
  exampleAnimation?.cancel();exampleAnimation=null;
}
function examplesStopped(){return motionStopped()||hovered||input.value.length>0;}
function scheduleExample(){
  if(examplesStopped()||exampleTimer||exampleAnimation)return;
  exampleTimer=setTimeout(async()=>{
    exampleTimer=0;
    if(examplesStopped())return;
    const generation=++exampleGeneration;
    try{
      exampleAnimation=example.animate([{opacity:1,transform:'translateY(0)'},{opacity:0,transform:'translateY(-5px)'}],{duration:180,easing:'ease-in',fill:'forwards'});
      await exampleAnimation.finished;
      if(generation!==exampleGeneration||examplesStopped())return;
      exampleIndex=(exampleIndex+1)%examples.length;
      example.textContent=examples[exampleIndex];
      exampleAnimation.cancel();
      exampleAnimation=example.animate([{opacity:0,transform:'translateY(5px)'},{opacity:1,transform:'translateY(0)'}],{duration:260,easing:'cubic-bezier(.2,.7,.2,1)',fill:'forwards'});
      await exampleAnimation.finished;
      if(generation!==exampleGeneration)return;
      exampleAnimation.cancel();exampleAnimation=null;scheduleExample();
    }catch{/* Cancellation holds the current example until motion can resume. */}
  },4300);
}
function finishCount(){
  cancelAnimationFrame(countFrame);countFrame=0;
  countAnimation?.cancel();countAnimation=null;
  digits.textContent=format.format(count);
}
function enterCount(){
  if(countStarted||!onscreen||document.hidden)return;
  countStarted=true;
  if(reduce.matches||paused||focused){finishCount();return;}
  countAnimation=qualifier.animate([{opacity:0,transform:'translateY(5px)'},{opacity:1,transform:'translateY(0)'}],{duration:500,easing:'cubic-bezier(.2,.7,.2,1)'});
  // The database value is also the static HTML and accessible value. Never invent a total.
  if(count===0n||count>BigInt(Number.MAX_SAFE_INTEGER))return;
  const animatedCount=Number(count);
  const start=performance.now();
  function tick(now){
    const progress=Math.min(1,(now-start)/950),eased=1-Math.pow(1-progress,3);
    digits.textContent=format.format(Math.floor(animatedCount*eased));
    if(progress<1&&!motionStopped())countFrame=requestAnimationFrame(tick);
    else finishCount();
  }
  digits.textContent='0';countFrame=requestAnimationFrame(tick);
}
function update(){
  pauseButton.textContent=paused?'Resume':'Pause';
  pauseButton.setAttribute('aria-label',paused?'Resume animations':'Pause animations');
  pauseButton.hidden=reduce.matches;
  root.dataset.hasQuery=String(input.value.length>0);
  send();
  if(examplesStopped())stopExamples();else scheduleExample();
  if(motionStopped())finishCount();
  enterCount();
}

example.textContent=examples[0];root.dataset.examplesReady='true';
form.addEventListener('focusin',()=>{focused=true;update();});
form.addEventListener('focusout',()=>{
  // Moving from the input to Search must keep the same held scene.
  queueMicrotask(()=>{focused=form.contains(document.activeElement);update();});
});
form.addEventListener('pointerenter',()=>{hovered=true;update();});
form.addEventListener('pointerleave',()=>{hovered=false;update();});
input.addEventListener('input',update);
pauseButton.addEventListener('click',()=>{paused=!paused;update();});
window.addEventListener('message',event=>{
  if(event.source!==window)return;
  if(event.data?.type==='qed-milky-ready'){ready=true;send();}
});
reduce.addEventListener('change',update);
document.addEventListener('visibilitychange',update);
const observer=new IntersectionObserver(entries=>{onscreen=entries[0].isIntersecting;update();},{threshold:.01});
observer.observe(root);
window.addEventListener('pagehide',event=>{
  suspended=true;update();
  if(!event.persisted)observer.disconnect();
});
window.addEventListener('pageshow',()=>{suspended=false;focused=form.contains(document.activeElement);observer.observe(root);update();});
update();
// The content is usable before this optional module loads or renders its first frame.
function loadBackground(){import(root.dataset.backgroundSrc).catch(()=>{});}
if('requestIdleCallback' in window)window.requestIdleCallback(loadBackground,{timeout:500});
else setTimeout(loadBackground,0);
