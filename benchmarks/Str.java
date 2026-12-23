public class Str { public static void main(String[] a){ long tot=0; for(int i=0;i<3000000;i++){ String s="key"+i; tot+=s.length(); } System.out.println(tot); } }
