from functools import reduce
a=list(range(1000)); tot=0
for r in range(20000): tot+=reduce(lambda p,x: p+x, filter(lambda x: x%2==0, map(lambda x: x*3+r, a)), 0)
print(tot)
