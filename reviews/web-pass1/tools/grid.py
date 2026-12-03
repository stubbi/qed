import sys
from PIL import Image
out=sys.argv[1]; h=int(sys.argv[2]); cols=int(sys.argv[3]); names=sys.argv[4:]
ims=[]
for n in names:
    y=0
    if ':' in n: n,y=n.split(':'); y=int(y)
    im=Image.open(f'shots/{n}.png').convert('RGB'); ims.append(im.crop((0,y,im.size[0],min(y+h,im.size[1]))))
w=max(i.size[0] for i in ims); rows=(len(ims)+cols-1)//cols
c=Image.new('RGB',(cols*(w+10),rows*(h+10)),(255,0,255))
for i,im in enumerate(ims): c.paste(im,((i%cols)*(w+10),(i//cols)*(h+10)))
c.save(out)
