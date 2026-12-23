public class Mandel { public static void main(String[] a){ long in=0; for(int y=0;y<1000;y++){ double ci=y*3.0/1000.0-1.5;
  for(int x=0;x<1000;x++){ double cr=x*3.0/1000.0-2.0, zr=0, zi=0; int k=0;
    while(k<100 && zr*zr+zi*zi<=4.0){ double t=zr*zr-zi*zi+cr; zi=2.0*zr*zi+ci; zr=t; k++; }
    if(k==100) in++; } } System.out.println(in); } }
