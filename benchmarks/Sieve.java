public class Sieve { public static void main(String[] a){ int n=20000000; long[] c=new long[n+1]; long k=0;
  for(long i=2;i<=n;i++) if(c[(int)i]==0){ k++; for(long j=i*i;j<=n;j+=i) c[(int)j]=1; }
  System.out.println(k); } }
