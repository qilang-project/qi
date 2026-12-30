def main():
    s=""
    for i in range(10000000): s+="ab" if i%3==0 else "cde"
    print(len(s), ord(s[-1]))
main()
