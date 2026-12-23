m={}
for i in range(1000000): m[f"k{i}"]=i
s=0
for i in range(1000000): s+=m[f"k{i}"]
print(s)
