# Independent work: twelve slow calls that depend on nothing but their
# argument, one after the other (what a plain Python program does).
def fibonacci(n):
    return n if n < 2 else fibonacci(n - 1) + fibonacci(n - 2)


results = [fibonacci(n) for n in [30, 31, 30, 31, 30, 31, 30, 31, 30, 31, 30, 31]]
print(sum(results))
