import numpy as np
n = 512
i = np.arange(n * n)
a = ((i % 7) * 0.5).reshape(n, n)
b = ((i % 5) * 0.25).reshape(n, n)
for _ in range(4):
    c = a @ b
print(int(c.sum()))
