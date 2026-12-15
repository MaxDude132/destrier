# Lists: build a million numbers, map, filter, sort and sum them.
numbers = [(n * 7919) % 1000003 for n in range(1000000)]
odd = [n for n in numbers if n % 2 == 1]
ordered = sorted(n // 2 for n in odd)
print(len(ordered))
print(sum(ordered))
print(ordered[len(ordered) // 2])
print(sum(list(reversed(numbers))[:3]) + max(numbers))
