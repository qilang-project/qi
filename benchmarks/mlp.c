#include <math.h>
#include <stdio.h>

#define N 2000
#define D 64
#define H 128
#define C 10

static long state = 42;
static double rnd(void) {
    state = (state * 1103515245 + 12345) % 2147483648L;
    return (double)state / 2147483648.0;
}

static double teacher[C * D], x[N * D], w1[H * D], w2[C * H], b1[H], b2[C];
static int label[N];

int main(void) {
    const int epochs = 5;
    const double lr = 0.01;
    for (int i = 0; i < C * D; i++) teacher[i] = rnd() * 2.0 - 1.0;
    for (int n = 0; n < N; n++) {
        for (int j = 0; j < D; j++) x[n * D + j] = rnd() * 2.0 - 1.0;
        int best = 0;
        double top = 0.0 - 1000000000.0;
        for (int c = 0; c < C; c++) {
            double s = 0.0;
            for (int j = 0; j < D; j++) s = s + teacher[c * D + j] * x[n * D + j];
            if (s > top) { top = s; best = c; }
        }
        label[n] = best;
    }
    for (int i = 0; i < H * D; i++) w1[i] = (rnd() * 2.0 - 1.0) * 0.1;
    for (int i = 0; i < C * H; i++) w2[i] = (rnd() * 2.0 - 1.0) * 0.1;

    double pre[H], h[H], o[C], go[C], gh[H];
    for (int e = 0; e < epochs; e++) {
        double total = 0.0;
        for (int n = 0; n < N; n++) {
            const double *xi = &x[n * D];
            for (int k = 0; k < H; k++) {
                double s = b1[k];
                for (int j = 0; j < D; j++) s = s + w1[k * D + j] * xi[j];
                pre[k] = s;
                h[k] = s > 0.0 ? s : 0.0;
            }
            double mx = 0.0 - 1000000000.0;
            for (int c = 0; c < C; c++) {
                double s = b2[c];
                for (int k = 0; k < H; k++) s = s + w2[c * H + k] * h[k];
                o[c] = s;
                if (s > mx) mx = s;
            }
            double es = 0.0;
            for (int c = 0; c < C; c++) es = es + exp(o[c] - mx);
            int y = label[n];
            total = total + log(es) - (o[y] - mx);
            for (int c = 0; c < C; c++) {
                go[c] = exp(o[c] - mx) / es;
                if (c == y) go[c] = go[c] - 1.0;
            }
            for (int k = 0; k < H; k++) {
                double s = 0.0;
                for (int c = 0; c < C; c++) s = s + w2[c * H + k] * go[c];
                gh[k] = pre[k] > 0.0 ? s : 0.0;
            }
            for (int c = 0; c < C; c++) {
                double g = lr * go[c];
                for (int k = 0; k < H; k++) w2[c * H + k] = w2[c * H + k] - g * h[k];
                b2[c] = b2[c] - g;
            }
            for (int k = 0; k < H; k++) {
                double g = lr * gh[k];
                for (int j = 0; j < D; j++) w1[k * D + j] = w1[k * D + j] - g * xi[j];
                b1[k] = b1[k] - g;
            }
        }
        printf("epoch %d loss %ld\n", e + 1, (long)round(total / N * 1000000.0));
    }
    int correct = 0;
    for (int n = 0; n < N; n++) {
        const double *xi = &x[n * D];
        for (int k = 0; k < H; k++) {
            double s = b1[k];
            for (int j = 0; j < D; j++) s = s + w1[k * D + j] * xi[j];
            h[k] = s > 0.0 ? s : 0.0;
        }
        int best = 0;
        double top = 0.0 - 1000000000.0;
        for (int c = 0; c < C; c++) {
            double s = b2[c];
            for (int k = 0; k < H; k++) s = s + w2[c * H + k] * h[k];
            if (s > top) { top = s; best = c; }
        }
        if (best == label[n]) correct++;
    }
    printf("acc %d/%d\n", correct, N);
    return 0;
}
