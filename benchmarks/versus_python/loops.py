# Integer loops: 20 million steps of arithmetic folded into one total.
total = 0
for n in range(20000000):
    total += (n * n + 3 * n) % 1000
print(total)
