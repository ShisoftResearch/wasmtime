const fs = require('node:fs');
const vm = require('node:vm');
const assert = require('node:assert/strict');
const html = fs.readFileSync('docs/shisoft/2026-11-09-transaction-component-map.html','utf8');
const script = html.match(/<script>([\s\S]*?)<\/script>/)[1];
const fakeElement = () => ({value:'',className:'',hidden:false,textContent:'',dataset:{},addEventListener(){},setAttribute(){},replaceChildren(){},append(){}});
const ids = Object.fromEntries(['cc','visibility','storage','mode','schedule','port','result','recipe','command','rust'].map(x=>[x,fakeElement()]));
Object.assign(ids.cc,{value:'optimistic'});Object.assign(ids.visibility,{value:'mvcc'});Object.assign(ids.storage,{value:'file'});Object.assign(ids.mode,{value:'interleaved'});Object.assign(ids.schedule,{value:'automatic'});
const context = vm.createContext({document:{getElementById:id=>ids[id],createElement:fakeElement,querySelectorAll:()=>[]}});
vm.runInContext(script,context);
let accepted=0,rejected=0;
for(const cc of ['optimistic','lockbased','no-wait','strict-2pl','timestamp','wait-die','wound-wait'])for(const visibility of ['mvcc','single'])for(const storage of ['file','volatile'])for(const mode of ['interleaved','exclusive','none'])for(const schedule of ['automatic','manual']) {
 for(const [id,value] of Object.entries({cc,visibility,storage,mode,schedule}))ids[id].value=value;
 vm.runInContext('update()',context);
 const valid = storage==='volatile' ? mode==='none'&&schedule==='manual' : mode==='exclusive'||mode==='interleaved'&&visibility==='mvcc'||mode==='none'&&schedule==='manual';
 assert.equal(ids.recipe.hidden,!valid,JSON.stringify({cc,visibility,storage,mode,schedule}));
 assert.equal(ids.result.className==='invalid',!valid);
 if(valid){accepted++;assert.match(ids.command.textContent,/--no-default-features/);assert.equal((ids.command.textContent.match(/transaction-cc-/g)||[]).length,1);assert.equal(ids.command.textContent.includes('transaction-mvcc'),visibility==='mvcc');assert.match(ids.rust.textContent,/store.configure_transaction_components/);}else rejected++;
}
assert.equal(accepted,70);assert.equal(rejected,98);
console.log(JSON.stringify({combinations:accepted+rejected,compatible:accepted,rejected},null,2));
