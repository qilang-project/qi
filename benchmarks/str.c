#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(){ long tot=0; for(long i=0;i<3000000;i++){ char *s=malloc(32); snprintf(s,32,"key%ld",i); tot+=strlen(s); free(s);} printf("%ld\n",tot); }
