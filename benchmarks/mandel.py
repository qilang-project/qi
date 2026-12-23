inn=0
for y in range(1000):
    ci=y*3.0/1000.0-1.5
    for x in range(1000):
        cr=x*3.0/1000.0-2.0; zr=zi=0.0; k=0
        while k<100 and zr*zr+zi*zi<=4.0:
            zr,zi=zr*zr-zi*zi+cr,2.0*zr*zi+ci; k+=1
        if k==100: inn+=1
print(inn)
