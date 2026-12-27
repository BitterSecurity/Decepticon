// Records util.parseEnv on fixed and pseudo-random inputs. Run: node dotenv.mjs
import { parseEnv } from "node:util";
let seed = 7;
const random = (n) => { seed = (seed * 1103515245 + 12345) & 0x7fffffff; return (seed >> 8) % n; };
const parts=["A","B","KEY","=","=","\n","\n"," ","\t","#","\"","'","`","\\n","export ","v1","x y","\r\n","==","é"];
const cases=["","A=1","A=1\nB=2","A=\nB=2","A= \nB=2","export A=1","=x\nB=1","A=\"a\\nb\" # c\nB=2","A='x\ny'\nB=3","A=`a`","A=\"open\nB=2","A=\"open","A='x' trailing\nB=1","A=1 # c","A=a#b","noeq\nA=1","A=1\nnoeq","#c","  A = 1  ","A=\"\"","A=\nB=","A=  "];
for(let i=0;i<600;i++){let s="";const n=1+random(12);for(let j=0;j<n;j++)s+=parts[random(parts.length)];cases.push(s);}
console.log(JSON.stringify(cases.map(input=>[input,Object.entries(parseEnv(input))])));
