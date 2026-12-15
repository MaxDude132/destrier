# Recursion: the naive Fibonacci function, one call tree of 30 million calls.
def fibonacci(n):
    return n if n < 2 else fibonacci(n - 1) + fibonacci(n - 2)


print(fibonacci(35))
