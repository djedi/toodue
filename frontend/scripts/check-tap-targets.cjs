// Run with playwright-core and Chrome installed. Verify actual hit testing, not just dimensions.
const {chromium}=require('playwright-core');
const assert=require('node:assert/strict');
const css=require('node:fs').readFileSync('src/app.css','utf8');
(async()=>{
 const browser=await chromium.launch({channel:'chrome'});
 try {
 for(const width of [320,390,768,1280]){
 const mobile=width<1000;
 const p=await browser.newPage({viewport:{width,height:800},hasTouch:mobile});
 await p.setContent(`<style>*{box-sizing:border-box;border:0 solid}button{padding:0;background:transparent}section{display:flex;overflow:hidden}${css}</style>`+['list','detail','subtask'].map(name=>`<section><button class="task-check" ${name==='subtask'?'data-subtask':''} aria-label="${name}" onclick="this.dataset.hit='yes'"></button><button>Task title</button></section>`).join(''));
 for(const button of await p.locator('.task-check').all()){
 const box=await button.boundingBox();
 const subtask=await button.getAttribute('data-subtask')!==null;
 const expected=mobile?48:subtask?16.8:20;
 assert.ok(Math.abs(box.width-expected)<0.1,`subtask=${subtask}: ${box.width}px, expected ${expected}px`);
 assert.equal(box.height,box.width);
 if(!mobile)continue;
 assert.equal(await button.evaluate(el=>getComputedStyle(el,'::before').width),'28px');
 await p.touchscreen.tap(box.x+3,box.y+3);
 assert.equal(await button.getAttribute('data-hit'),'yes');
 }
 console.log(width,'passed');await p.close();
 }
 }finally{await browser.close()}
})();