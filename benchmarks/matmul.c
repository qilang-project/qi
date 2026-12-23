#include <stdio.h>
#define NN 512
static double a[NN*NN], b[NN*NN], c[NN*NN];
int main(void){ int n=NN;
  for(int i=0;i<n*n;i++){ a[i]=(i%7)*0.5; b[i]=(i%5)*0.25; }
  for(int r=0;r<4;r++){ for(int i=0;i<n*n;i++) c[i]=0.0;
    for(int i=0;i<n;i++) for(int k=0;k<n;k++){ double x=a[i*n+k]; int row=i*n, col=k*n;
      for(int j=0;j<n;j++) c[row+j]=c[row+j]+x*b[col+j]; } }
  double s=0; for(int i=0;i<n*n;i++) s+=c[i]; printf("%ld\n",(long)s); }
