# 同一个 MLP、同一份数据和初始化、同样逐样本 SGD，矩阵运算交给 NumPy（BLAS）。
# 求和顺序不同，损失在 1e-6 刻度上可能与逐元素循环版有个位数差异。
import numpy as np

N, D, H, C = 2000, 64, 128, 10
EPOCHS, LR = 5, 0.01
state = 42


def rnd():
    global state
    state = (state * 1103515245 + 12345) % 2147483648
    return state / 2147483648.0


teacher = np.array([rnd() * 2.0 - 1.0 for _ in range(C * D)]).reshape(C, D)
x = np.empty((N, D))
for n in range(N):
    x[n] = [rnd() * 2.0 - 1.0 for _ in range(D)]
label = np.argmax(x @ teacher.T, axis=1)
w1 = (np.array([rnd() for _ in range(H * D)]) * 2.0 - 1.0).reshape(H, D) * 0.1
w2 = (np.array([rnd() for _ in range(C * H)]) * 2.0 - 1.0).reshape(C, H) * 0.1
b1 = np.zeros(H)
b2 = np.zeros(C)

for e in range(EPOCHS):
    total = 0.0
    for n in range(N):
        xi = x[n]
        pre = w1 @ xi + b1
        h = np.maximum(pre, 0.0)
        o = w2 @ h + b2
        mx = o.max()
        ex = np.exp(o - mx)
        es = ex.sum()
        y = label[n]
        total += np.log(es) - (o[y] - mx)
        go = ex / es
        go[y] -= 1.0
        gh = (w2.T @ go) * (pre > 0.0)
        w2 -= LR * np.outer(go, h)
        b2 -= LR * go
        w1 -= LR * np.outer(gh, xi)
        b1 -= LR * gh
    print(f"epoch {e + 1} loss {round(total / N * 1000000.0)}")

h = np.maximum(x @ w1.T + b1, 0.0)
pred = np.argmax(h @ w2.T + b2, axis=1)
print(f"acc {int((pred == label).sum())}/{N}")
