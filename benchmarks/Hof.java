import java.util.stream.LongStream;
public class Hof { public static void main(String[] v){ long[] a=LongStream.range(0,1000).toArray(); long tot=0; for(int i=0;i<20000;i++){ final long r=i; tot+=LongStream.of(a).map(x->x*3+r).filter(x->x%2==0).reduce(0,(p,x)->p+x); } System.out.println(tot); } }
