// Run against local Vite with playwright-core installed and CHROME set.
import {chromium} from 'playwright-core';
import assert from 'node:assert/strict';
const browser = await chromium.launch({executablePath:process.env.CHROME});
try {
for (const width of [390,1200]) {
 const p=await browser.newPage({viewport:{width,height:844},hasTouch:width===390,serviceWorkers:'block'});
 p.setDefaultTimeout(4500);
 p.on('pageerror',e=>console.error(e.message));
 const tasks=['Parent','Child'].map((name,i)=>({name,id:i+1,project_id:1,parent_id:i?1:null,priority:1,description:'',completed_at:null,subtask_count:i?0:1,subtask_done_count:0,due_date:new Date().toLocaleDateString('sv-SE')}));
 await p.route('**/api/**',async r=>{
 const path=new URL(r.request().url()).pathname.replace(/^\/api/,'');
 let json=({'/auth/me':{id:1,name:'Test'},'/projects':[{id:1,is_inbox:true,name:'Inbox',members:[]}],'/tasks':tasks,'/templates':[]})[path]??[];
 const t=tasks.find(t=>path===`/tasks/${t.id}`);
 if(t && r.request().method()==='PATCH'){await new Promise(resolve=>setTimeout(resolve,250));json=Object.assign(t,r.request().postDataJSON());}
 else if(t)json={task:t,subtasks:tasks.filter(x=>x.parent_id===t.id),attachments:[],comments:[]};
 await r.fulfill({json});});
 await p.goto('http://127.0.0.1:5274');
 const click=l=>width===390?l.tap():l.click();
 await click(p.getByText('Parent',{exact:true}).first());
 await p.getByLabel('Toggle subtask').waitFor();
 const edit=p.getByRole('button',{name:'Edit subtask: Child',exact:true});
 assert.equal(await edit.count(),1,'subtask must have an edit button');
 await click(edit);
 const title=p.locator('input.text-lg');
 await p.waitForFunction(()=>document.querySelector('input.text-lg')?.value==='Child');
 await title.fill('Updated');
 await click(p.getByRole('button',{name:'Back to parent task'}));
 await p.getByRole('button',{name:'Edit subtask: Updated'}).waitFor();
 assert.equal(tasks[0].name,'Parent');assert.equal(tasks[1].completed_at,null);
 await p.reload();await click(p.getByText('Parent',{exact:true}).first());
 await p.getByRole('button',{name:'Edit subtask: Updated'}).waitFor();
 console.log('PASS',width);await p.close();
}
} finally {await browser.close()}
