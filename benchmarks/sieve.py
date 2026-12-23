n=20000000; c=bytearray(n+1); k=0
for i in range(2,n+1):
    if not c[i]:
        k+=1
        for j in range(i*i,n+1,i): c[j]=1
print(k)
