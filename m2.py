import json, os, subprocess, math
BIN=os.environ["MAIYULAO_CAD_BIN"]
def g(c,v): return f"{c}\n{v}\n"
def mtext(val,extra,n):
    return g(0,"MTEXT")+g(8,"T")+g(10,5)+g(20,60)+g(30,0)+g(40,2)+g(41,20)+g(1,val)+extra+g(210,n[0])+g(220,n[1])+g(230,n[2])
c,s=math.cos(math.radians(170)),math.sin(math.radians(170))
ents=(mtext("A50",g(50,10),(0,0,-1))
 +mtext("B11",g(11,c)+g(21,s)+g(31,0),(0,0,-1))
 +mtext("C11P",g(11,c)+g(21,s)+g(31,0),(0,0,1))
 +mtext("D50P",g(50,10),(0,0,1)))
ws="/tmp/r998/ws2"; os.makedirs(ws,exist_ok=True)
open(ws+"/s.dxf","w").write(g(0,"SECTION")+g(2,"ENTITIES")+ents+g(0,"ENDSEC")+g(0,"EOF"))
code='''const doc = cad.open("s.dxf"); const dc = doc.decompile({include_code:true});
return { src: doc.texts().map(t=>[t.text,t.rotation]), ents: dc.entities.map(e=>[e.value,e.rotation_deg]) };'''
p=subprocess.run([BIN,"eval","--code",code,"--workspace",ws],capture_output=True,text=True,timeout=60)
print(p.stdout[:3000])
