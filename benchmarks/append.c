#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef struct { char *p; size_t len, cap; } Buf;
static void push(Buf *b, const char *s, size_t n){ if(b->len+n>b->cap){ b->cap=(b->len+n)*2; b->p=realloc(b->p,b->cap); } memcpy(b->p+b->len,s,n); b->len+=n; }
int main(){ Buf b={0}; for(long i=0;i<10000000;i++){ if(i%3==0) push(&b,"ab",2); else push(&b,"cde",3); } printf("%zu %d\n",b.len,b.p[b.len-1]); free(b.p); }
