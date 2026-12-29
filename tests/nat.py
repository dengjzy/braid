"""Two independent endpoint filters with stable external mappings. Run in a fresh netns."""
import os
import selectors
import socket
import struct
import time
from pathlib import Path

sel = selectors.DefaultSelector()
def bind(ip,port):
    s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
    s.bind((ip,port))
    sel.register(s,selectors.EVENT_READ)
    return s

stun=bind(os.getenv('STUN_LISTEN','127.0.0.1'),3478)
ports=[39511,39512]
external=[bind('192.0.2.'+str(i+1),45001+i) for i in range(2)]
opened=[0,0]
while True:
    for event,_ in sel.select():
        s=event.fileobj
        b,src=s.recvfrom(8192)
        if src[1] not in ports:
            continue
        index=ports.index(src[1])
        if s==stun:
            assert len(b)==20 and b[:4]==bytes.fromhex('00010000')
            ip,port=external[index].getsockname()
            val=struct.pack('!HHHHI',32,8,1,port^0x2112,int.from_bytes(socket.inet_aton(ip),'big')^0x2112a442)
            s.sendto(bytes.fromhex('0101000c')+b[4:]+val,src)
        elif s==external[1-index] and not Path('block').exists():
            opened[index]=time.monotonic()
            if time.monotonic()-opened[1-index]<20:
                external[index].sendto(b,('127.0.0.1',ports[1-index]))
