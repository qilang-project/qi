import math

N, D, H, C = 2000, 64, 128, 10
EPOCHS, LR = 5, 0.01
state = 42


def rnd():
    global state
    state = (state * 1103515245 + 12345) % 2147483648
    return state / 2147483648.0


teacher = [rnd() * 2.0 - 1.0 for _ in range(C * D)]
x = [0.0] * (N * D)
label = [0] * N
for n in range(N):
    for j in range(D):
        x[n * D + j] = rnd() * 2.0 - 1.0
    best, top = 0, 0.0 - 1000000000.0
    for c in range(C):
        s = 0.0
        for j in range(D):
            s = s + teacher[c * D + j] * x[n * D + j]
        if s > top:
            top, best = s, c
    label[n] = best
w1 = [(rnd() * 2.0 - 1.0) * 0.1 for _ in range(H * D)]
w2 = [(rnd() * 2.0 - 1.0) * 0.1 for _ in range(C * H)]
b1 = [0.0] * H
b2 = [0.0] * C
pre = [0.0] * H
h = [0.0] * H
o = [0.0] * C
go = [0.0] * C
gh = [0.0] * H

for e in range(EPOCHS):
    total = 0.0
    for n in range(N):
        base = n * D
        for k in range(H):
            s = b1[k]
            row = k * D
            for j in range(D):
                s = s + w1[row + j] * x[base + j]
            pre[k] = s
            h[k] = s if s > 0.0 else 0.0
        mx = 0.0 - 1000000000.0
        for c in range(C):
            s = b2[c]
            row = c * H
            for k in range(H):
                s = s + w2[row + k] * h[k]
            o[c] = s
            if s > mx:
                mx = s
        es = 0.0
        for c in range(C):
            es = es + math.exp(o[c] - mx)
        y = label[n]
        total = total + math.log(es) - (o[y] - mx)
        for c in range(C):
            go[c] = math.exp(o[c] - mx) / es
            if c == y:
                go[c] = go[c] - 1.0
        for k in range(H):
            s = 0.0
            for c in range(C):
                s = s + w2[c * H + k] * go[c]
            gh[k] = s if pre[k] > 0.0 else 0.0
        for c in range(C):
            g = LR * go[c]
            row = c * H
            for k in range(H):
                w2[row + k] = w2[row + k] - g * h[k]
            b2[c] = b2[c] - g
        for k in range(H):
            g = LR * gh[k]
            row = k * D
            for j in range(D):
                w1[row + j] = w1[row + j] - g * x[base + j]
            b1[k] = b1[k] - g
    avg = total / N
    print(f"epoch {e + 1} loss {round(avg * 1000000.0)}")

correct = 0
for n in range(N):
    base = n * D
    for k in range(H):
        s = b1[k]
        for j in range(D):
            s = s + w1[k * D + j] * x[base + j]
        h[k] = s if s > 0.0 else 0.0
    best, top = 0, 0.0 - 1000000000.0
    for c in range(C):
        s = b2[c]
        for k in range(H):
            s = s + w2[c * H + k] * h[k]
        if s > top:
            top, best = s, c
    if best == label[n]:
        correct += 1
print(f"acc {correct}/{N}")
