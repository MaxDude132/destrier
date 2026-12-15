# Maps: count 500,000 words drawn from 20,000 distinct ones, one key at a
# time, then read every count back.
def word(n):
    return f"w{(n * 7919) % 20000}"


counts = {}
for n in range(500000):
    key = word(n)
    counts[key] = counts.get(key, 0) + 1

total = 0
for n in range(200000):
    total += counts.get(word(n), 0)

print(len(counts))
print(total)
print(sorted(counts)[0])
