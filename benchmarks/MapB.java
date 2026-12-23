import java.util.HashMap;
public class MapB { public static void main(String[] a){ HashMap<String,Long> m=new HashMap<>(); for(long i=0;i<1000000;i++) m.put("k"+i,i);
  long s=0; for(long i=0;i<1000000;i++) s+=m.get("k"+i); System.out.println(s); } }
