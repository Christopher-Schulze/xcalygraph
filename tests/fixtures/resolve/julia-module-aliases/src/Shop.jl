module Shop
struct Plain end #@plain
Plain(a::Int) = Plain() #@plain1
sell(a::Int) = a + 1 #@sell
include("tools.jl")
end
